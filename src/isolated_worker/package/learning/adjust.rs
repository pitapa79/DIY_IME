//! Manual adjustments of a personal dictionary (#419): per reading and surface,
//! a weight (-1000..=1000) and/or "do not show". They may name any word,
//! registered or from a normal dictionary; the original dictionaries are never
//! changed. Nothing is added or removed automatically.
//!
//! Like personal words, `personal_adjustments` reads an in-memory copy only;
//! edits come from the Editor, run on the store thread and are used from the
//! next conversion. Applying them is the rerank node's job (priority: do not
//! show > weight > learning); the Host only answers what was set.
use std::{collections::HashMap, sync::mpsc, time::Duration};

use super::{
    EditError, Job, LearningStore, Worker, now,
    personal::{MAX_READING_CHARS, MAX_WORDS_PER_EDIT, Word, valid_reading, valid_surface},
    sqlite, valid_target,
};
use crate::personal::{MAX_WEIGHT, MIN_WEIGHT};

/// Adjustments kept per personal dictionary. More are refused, none removed.
pub const MAX_ADJUSTMENTS_PER_DICTIONARY: usize = 50_000;
/// Rows one list page may return.
pub const MAX_ADJUST_LIST_ROWS: usize = 1000;

/// One adjustment. Weight 0 without `suppressed` means "no adjustment".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adjustment {
    pub reading: String,
    pub surface: String,
    pub weight: i32,
    pub suppressed: bool,
}

impl Adjustment {
    fn valid(&self) -> bool {
        valid_reading(&self.reading)
            && valid_surface(&self.surface)
            && (MIN_WEIGHT..=MAX_WEIGHT).contains(&self.weight)
    }
    fn empty(&self) -> bool {
        self.weight == 0 && !self.suppressed
    }
}

/// A listed adjustment with its update time (seconds since 1970).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjustEntry {
    pub adjustment: Adjustment,
    pub updated: i64,
}

/// One page of a listing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdjustPage {
    pub total: usize,
    pub entries: Vec<AdjustEntry>,
}

/// Result of a set: rows written and rows removed (weight 0, shown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AdjustSet {
    pub set: usize,
    pub removed: usize,
    full: bool,
}

/// What an adjustment lookup could answer, per asked surface: (weight, suppressed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdjustLookup {
    Values(Vec<(i32, bool)>),
    NotReady,
    Unavailable,
}

pub(super) enum AdjustJob {
    List {
        dictionary: String,
        query: String,
        offset: usize,
        limit: usize,
        done: mpsc::SyncSender<Result<AdjustPage, EditError>>,
    },
    Set {
        dictionary: String,
        items: Vec<Adjustment>,
        done: mpsc::SyncSender<Result<AdjustSet, EditError>>,
    },
    /// `None` deletes every adjustment of the dictionary.
    Delete {
        dictionary: String,
        words: Option<Vec<Word>>,
        done: mpsc::SyncSender<Result<usize, EditError>>,
    },
}

impl AdjustJob {
    pub(super) fn refuse(self) {
        match self {
            Self::List { done, .. } => drop(done.send(Err(EditError::Unavailable))),
            Self::Set { done, .. } => drop(done.send(Err(EditError::Unavailable))),
            Self::Delete { done, .. } => drop(done.send(Err(EditError::Unavailable))),
        }
    }
}

/// In-memory copy of one dictionary's adjustments: reading -> surface -> (weight, suppressed).
#[derive(Default)]
pub(super) struct Table {
    values: HashMap<String, HashMap<String, (i32, bool)>>,
    pub(super) used: u64,
}

fn ask<T>(
    store: &LearningStore,
    job: impl FnOnce(mpsc::SyncSender<Result<T, EditError>>) -> AdjustJob,
    timeout: Duration,
) -> Result<T, EditError> {
    let (done, wait) = mpsc::sync_channel(1);
    store
        .jobs
        .send(Job::Adjust(job(done)))
        .map_err(|_| EditError::Unavailable)?;
    wait.recv_timeout(timeout)
        .map_err(|_| EditError::Unavailable)?
}

impl LearningStore {
    /// (weight, suppressed) for each of `surfaces` read as `reading`. Memory only.
    pub fn personal_adjustments(
        &self,
        dictionary: &str,
        reading: &str,
        surfaces: &[&str],
    ) -> AdjustLookup {
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false) {
            return AdjustLookup::Unavailable;
        }
        if !valid_target(dictionary) || !valid_reading(reading) {
            return AdjustLookup::Values(vec![(0, false); surfaces.len()]);
        }
        memory.clock += 1;
        let clock = memory.clock;
        let Some(table) = memory.adjustments.get_mut(dictionary) else {
            drop(memory);
            self.preload_adjustments(dictionary);
            return AdjustLookup::NotReady;
        };
        table.used = clock;
        let row = table.values.get(reading);
        let values = surfaces
            .iter()
            .map(|surface| {
                row.and_then(|row| row.get(*surface))
                    .copied()
                    .unwrap_or((0, false))
            })
            .collect();
        if !memory.refreshing {
            memory.refreshing = self.jobs.try_send(Job::Refresh).is_ok();
        }
        AdjustLookup::Values(values)
    }

    /// Every (surface, weight, suppressed) set under each of `readings` (#425, search
    /// bias). Memory only; `None` while loading or when the store is off. Surfaces of one
    /// reading come sorted by text.
    pub fn span_adjustments(
        &self,
        dictionary: &str,
        readings: &[&str],
    ) -> Option<Vec<Vec<(String, i32, bool)>>> {
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false) || !valid_target(dictionary) {
            return None;
        }
        memory.clock += 1;
        let clock = memory.clock;
        let Some(table) = memory.adjustments.get_mut(dictionary) else {
            drop(memory);
            self.preload_adjustments(dictionary);
            return None;
        };
        table.used = clock;
        let answer = readings
            .iter()
            .map(|reading| {
                let mut row: Vec<(String, i32, bool)> = table
                    .values
                    .get(*reading)
                    .map(|row| {
                        row.iter()
                            .filter(|(_, (weight, hidden))| *weight != 0 || *hidden)
                            .map(|(surface, (weight, hidden))| (surface.clone(), *weight, *hidden))
                            .collect()
                    })
                    .unwrap_or_default();
                row.sort_by(|a, b| a.0.cmp(&b.0));
                row
            })
            .collect();
        if !memory.refreshing {
            memory.refreshing = self.jobs.try_send(Job::Refresh).is_ok();
        }
        Some(answer)
    }

    /// Starts loading a dictionary's adjustments so lookups find them ready.
    pub fn preload_adjustments(&self, dictionary: &str) {
        if !valid_target(dictionary) {
            return;
        }
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false)
            || memory.adjustments.contains_key(dictionary)
            || memory.loading_adjust.iter().any(|n| n == dictionary)
        {
            return;
        }
        memory.loading_adjust.push(dictionary.to_owned());
        drop(memory);
        if self
            .jobs
            .try_send(Job::LoadAdjust(dictionary.to_owned()))
            .is_err()
        {
            self.memory
                .lock()
                .unwrap()
                .loading_adjust
                .retain(|n| n != dictionary);
        }
    }

    /// One page of adjustments, newest first, optionally only those whose
    /// reading or surface contains `query`.
    pub fn adjust_list(
        &self,
        dictionary: &str,
        query: &str,
        offset: usize,
        limit: usize,
        timeout: Duration,
    ) -> Result<AdjustPage, EditError> {
        if !valid_target(dictionary)
            || query.chars().count() > MAX_READING_CHARS
            || query.chars().any(char::is_control)
            || !(1..=MAX_ADJUST_LIST_ROWS).contains(&limit)
            || offset > MAX_ADJUSTMENTS_PER_DICTIONARY
        {
            return Err(EditError::Invalid);
        }
        let (dictionary, query) = (dictionary.to_owned(), query.to_owned());
        ask(
            self,
            |done| AdjustJob::List {
                dictionary,
                query,
                offset,
                limit,
                done,
            },
            timeout,
        )
    }

    /// Sets adjustments, all or none. Weight 0 without suppression removes the row.
    pub fn adjust_set(
        &self,
        dictionary: &str,
        items: Vec<Adjustment>,
        timeout: Duration,
    ) -> Result<AdjustSet, EditError> {
        if !valid_target(dictionary)
            || items.is_empty()
            || items.len() > MAX_WORDS_PER_EDIT
            || !items.iter().all(Adjustment::valid)
        {
            return Err(EditError::Invalid);
        }
        let dictionary = dictionary.to_owned();
        ask(
            self,
            |done| AdjustJob::Set {
                dictionary,
                items,
                done,
            },
            timeout,
        )
    }

    /// Deletes the adjustments of `words`, or all of them with `None`.
    /// Registered words and learning are never touched.
    pub fn adjust_delete(
        &self,
        dictionary: &str,
        words: Option<Vec<Word>>,
        timeout: Duration,
    ) -> Result<usize, EditError> {
        if !valid_target(dictionary)
            || words.as_ref().is_some_and(|words| {
                words.is_empty()
                    || words.len() > MAX_WORDS_PER_EDIT
                    || !words
                        .iter()
                        .all(|w| valid_reading(&w.reading) && valid_surface(&w.surface))
            })
        {
            return Err(EditError::Invalid);
        }
        let dictionary = dictionary.to_owned();
        ask(
            self,
            |done| AdjustJob::Delete {
                dictionary,
                words,
                done,
            },
            timeout,
        )
    }
}

impl Worker {
    fn read_adjustments(&self, dictionary: &str) -> Result<Table, sqlite::Error> {
        let mut values: HashMap<String, HashMap<String, (i32, bool)>> = HashMap::new();
        let mut statement = self.connection.prepare(
            "SELECT reading, surface, weight, suppressed FROM personal_adjust WHERE dictionary = ?1",
        )?;
        statement.bind_text(1, dictionary)?;
        while statement.step()? {
            if let (Some(reading), Some(surface)) = (statement.text(0), statement.text(1)) {
                let weight = i32::try_from(
                    statement
                        .int(2)
                        .clamp(i64::from(MIN_WEIGHT), i64::from(MAX_WEIGHT)),
                )
                .unwrap_or(0);
                values
                    .entry(reading)
                    .or_default()
                    .insert(surface, (weight, statement.int(3) != 0));
            }
        }
        Ok(Table { values, used: 0 })
    }

    fn install_adjustments(&self, name: &str, mut table: Table) {
        let mut memory = self.memory.lock().unwrap();
        memory.loading_adjust.retain(|n| n != name);
        table.used = memory.clock;
        if !memory.adjustments.contains_key(name)
            && memory.adjustments.len() >= super::MAX_LOADED_TARGETS
            && let Some(oldest) = memory
                .adjustments
                .iter()
                .min_by_key(|(_, t)| t.used)
                .map(|(n, _)| n.clone())
        {
            memory.adjustments.remove(&oldest);
        }
        memory.adjustments.insert(name.to_owned(), table);
    }

    pub(super) fn load_adjustments(&mut self, dictionary: &str) -> Result<(), sqlite::Error> {
        let loaded = self.read_adjustments(dictionary)?;
        self.install_adjustments(dictionary, loaded);
        Ok(())
    }

    /// Reloads every dictionary's adjustments that are in memory.
    pub(super) fn refresh_adjustments(&mut self) -> Result<(), sqlite::Error> {
        let names: Vec<String> = self
            .memory
            .lock()
            .unwrap()
            .adjustments
            .keys()
            .cloned()
            .collect();
        for name in names {
            self.load_adjustments(&name)?;
        }
        Ok(())
    }

    fn after_adjust(&mut self, dictionary: &str) -> Result<(), sqlite::Error> {
        self.data_version = self.connection.query_i64("PRAGMA data_version")?;
        let loaded = self
            .memory
            .lock()
            .unwrap()
            .adjustments
            .contains_key(dictionary);
        if loaded {
            self.load_adjustments(dictionary)?;
        }
        Ok(())
    }

    fn count_adjustments(&self, dictionary: &str) -> Result<usize, sqlite::Error> {
        let mut statement = self
            .connection
            .prepare("SELECT count(*) FROM personal_adjust WHERE dictionary = ?1")?;
        statement.bind_text(1, dictionary)?;
        statement.step()?;
        Ok(usize::try_from(statement.int(0).max(0)).unwrap_or(usize::MAX))
    }

    fn adjust_rows(
        &self,
        dictionary: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<AdjustPage, sqlite::Error> {
        let filter =
            "dictionary = ?1 AND (?2 = '' OR instr(reading, ?2) > 0 OR instr(surface, ?2) > 0)";
        let mut total = self.connection.prepare(&format!(
            "SELECT count(*) FROM personal_adjust WHERE {filter}"
        ))?;
        total.bind_text(1, dictionary)?;
        total.bind_text(2, query)?;
        total.step()?;
        let total = usize::try_from(total.int(0).max(0)).unwrap_or(0);
        let mut rows = self.connection.prepare(&format!(
            "SELECT reading, surface, weight, suppressed, updated FROM personal_adjust
             WHERE {filter} ORDER BY updated DESC, reading, surface LIMIT ?3 OFFSET ?4"
        ))?;
        rows.bind_text(1, dictionary)?;
        rows.bind_text(2, query)?;
        rows.bind_int(3, i64::try_from(limit).unwrap_or(0))?;
        rows.bind_int(4, i64::try_from(offset).unwrap_or(0))?;
        let mut entries = Vec::new();
        while rows.step()? {
            if let (Some(reading), Some(surface)) = (rows.text(0), rows.text(1)) {
                entries.push(AdjustEntry {
                    adjustment: Adjustment {
                        reading,
                        surface,
                        weight: i32::try_from(rows.int(2)).unwrap_or(0),
                        suppressed: rows.int(3) != 0,
                    },
                    updated: rows.int(4),
                });
            }
        }
        Ok(AdjustPage { total, entries })
    }

    fn exists_adjustment(
        &self,
        dictionary: &str,
        item: &Adjustment,
    ) -> Result<bool, sqlite::Error> {
        let mut statement = self.connection.prepare(
            "SELECT 1 FROM personal_adjust WHERE dictionary = ?1 AND reading = ?2 AND surface = ?3",
        )?;
        statement.bind_text(1, dictionary)?;
        statement.bind_text(2, &item.reading)?;
        statement.bind_text(3, &item.surface)?;
        statement.step()
    }

    /// Writes `items` (later duplicates win), all or none.
    fn set_adjustments(
        &mut self,
        dictionary: &str,
        items: &[Adjustment],
    ) -> Result<AdjustSet, sqlite::Error> {
        let at = now();
        // The last value given for a word is the one kept.
        let mut last: Vec<&Adjustment> = Vec::new();
        for item in items {
            if let Some(slot) = last
                .iter_mut()
                .find(|e| e.reading == item.reading && e.surface == item.surface)
            {
                *slot = item;
            } else {
                last.push(item);
            }
        }
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let mut new = 0;
        for item in &last {
            if !item.empty() && !self.exists_adjustment(dictionary, item)? {
                new += 1;
            }
        }
        if self.count_adjustments(dictionary)? + new > self.personal_limit {
            self.connection.execute_batch("ROLLBACK")?;
            return Ok(AdjustSet {
                full: true,
                ..AdjustSet::default()
            });
        }
        let mut result = AdjustSet::default();
        let mut upsert = self.connection.prepare(
            "INSERT INTO personal_adjust(dictionary, reading, surface, weight, suppressed, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(dictionary, reading, surface) DO UPDATE SET
               weight = excluded.weight, suppressed = excluded.suppressed,
               updated = excluded.updated",
        )?;
        let mut remove = self.connection.prepare(
            "DELETE FROM personal_adjust WHERE dictionary = ?1 AND reading = ?2 AND surface = ?3",
        )?;
        for item in &last {
            if item.empty() {
                remove.reset()?;
                remove.bind_text(1, dictionary)?;
                remove.bind_text(2, &item.reading)?;
                remove.bind_text(3, &item.surface)?;
                remove.run()?;
                result.removed += usize::try_from(self.connection.changes()).unwrap_or(0);
            } else {
                upsert.reset()?;
                upsert.bind_text(1, dictionary)?;
                upsert.bind_text(2, &item.reading)?;
                upsert.bind_text(3, &item.surface)?;
                upsert.bind_int(4, i64::from(item.weight))?;
                upsert.bind_int(5, i64::from(item.suppressed))?;
                upsert.bind_int(6, at)?;
                upsert.run()?;
                result.set += 1;
            }
        }
        drop((upsert, remove));
        self.connection.execute_batch("COMMIT")?;
        self.after_adjust(dictionary)?;
        Ok(result)
    }

    fn delete_adjustments(
        &mut self,
        dictionary: &str,
        words: Option<&[Word]>,
    ) -> Result<usize, sqlite::Error> {
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let mut deleted = 0;
        match words {
            None => {
                let mut all = self
                    .connection
                    .prepare("DELETE FROM personal_adjust WHERE dictionary = ?1")?;
                all.bind_text(1, dictionary)?;
                all.run()?;
                deleted = usize::try_from(self.connection.changes()).unwrap_or(0);
            }
            Some(words) => {
                let mut one = self.connection.prepare(
                    "DELETE FROM personal_adjust
                     WHERE dictionary = ?1 AND reading = ?2 AND surface = ?3",
                )?;
                for word in words {
                    one.reset()?;
                    one.bind_text(1, dictionary)?;
                    one.bind_text(2, &word.reading)?;
                    one.bind_text(3, &word.surface)?;
                    one.run()?;
                    deleted += usize::try_from(self.connection.changes()).unwrap_or(0);
                }
            }
        }
        self.connection.execute_batch("COMMIT")?;
        self.after_adjust(dictionary)?;
        Ok(deleted)
    }

    /// Runs one Editor request about adjustments. Returns false when the store must stop.
    pub(super) fn adjust(&mut self, job: AdjustJob) -> bool {
        fn answer<T>(result: Result<Option<T>, ()>) -> Result<T, EditError> {
            match result {
                Ok(Some(value)) => Ok(value),
                Ok(None) => Err(EditError::Busy),
                Err(()) => Err(EditError::Unavailable),
            }
        }
        match job {
            AdjustJob::List {
                dictionary,
                query,
                offset,
                limit,
                done,
            } => {
                let result = self.guard(|w| w.adjust_rows(&dictionary, &query, offset, limit));
                let ok = result.is_ok();
                let _ = done.send(answer(result));
                ok
            }
            AdjustJob::Set {
                dictionary,
                items,
                done,
            } => {
                let result = self.guard(|w| w.set_adjustments(&dictionary, &items));
                let ok = result.is_ok();
                let _ = done.send(answer(result).and_then(|set| {
                    if set.full {
                        Err(EditError::Full)
                    } else {
                        Ok(set)
                    }
                }));
                ok
            }
            AdjustJob::Delete {
                dictionary,
                words,
                done,
            } => {
                let result = self.guard(|w| w.delete_adjustments(&dictionary, words.as_deref()));
                let ok = result.is_ok();
                let _ = done.send(answer(result));
                ok
            }
        }
    }
}

#[cfg(test)]
mod tests;
