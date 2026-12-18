//! Personal dictionary (#418): words the user registered explicitly, kept in
//! the same store file as learning but in their own table and with their own
//! permission. Nothing is learned or removed automatically.
//!
//! `personal_lookup` reads an in-memory copy, like learning lookups. Edits come
//! from the Editor only, run on the store thread and update that copy, so a
//! change is used from the next conversion.
use std::{collections::HashMap, sync::mpsc, time::Duration};

use super::{Job, LearningStore, Worker, now, sqlite, valid_target};

/// Words kept per personal dictionary. Registration beyond this is refused.
pub const MAX_WORDS_PER_DICTIONARY: usize = 50_000;
/// Longest reading, in characters.
pub const MAX_READING_CHARS: usize = 64;
/// Longest surface, in UTF-16 units.
pub const MAX_SURFACE_UTF16: usize = 256;
/// Words one add or delete may carry (an import is sent in parts).
pub const MAX_WORDS_PER_EDIT: usize = 1000;
/// Rows one list page may return (an export reads several pages).
pub const MAX_LIST_ROWS: usize = 1000;

/// A reading: 1 to 64 characters of what a kana converter produces: hiragana,
/// the long-vowel mark and Japanese punctuation, and ASCII or full-width
/// letters, digits and symbols. No kanji, katakana, spaces or controls.
pub fn valid_reading(reading: &str) -> bool {
    let count = reading.chars().count();
    (1..=MAX_READING_CHARS).contains(&count) && reading.chars().all(reading_char)
}

fn reading_char(c: char) -> bool {
    matches!(c,
        '\u{3041}'..='\u{309F}' // hiragana, voicing marks, ゝゞ
        | 'ー' | '・' | '、' | '。' | '「' | '」' | '〜'
        | '!'..='~' // ASCII letters, digits and symbols
        | '\u{FF01}'..='\u{FF5E}') // full-width forms
}

/// A surface: 1 to 256 UTF-16 units, no control characters, no surrounding spaces.
pub fn valid_surface(surface: &str) -> bool {
    !surface.is_empty()
        && surface.encode_utf16().count() <= MAX_SURFACE_UTF16
        && surface.trim() == surface
        && !surface.chars().any(char::is_control)
}

/// One registered word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub reading: String,
    pub surface: String,
}

impl Word {
    pub fn new(reading: &str, surface: &str) -> Self {
        Self {
            reading: reading.to_owned(),
            surface: surface.to_owned(),
        }
    }
    fn valid(&self) -> bool {
        valid_reading(&self.reading) && valid_surface(&self.surface)
    }
}

/// A listed word with its dates (seconds since 1970).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub reading: String,
    pub surface: String,
    pub created: i64,
    pub updated: i64,
}

/// What a personal-dictionary lookup could answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonalLookup {
    /// Surfaces registered for the reading, oldest first (empty when none).
    Words(Vec<String>),
    /// The dictionary is still loading; no personal words this time.
    NotReady,
    /// The store is off for this Host.
    Unavailable,
}

/// Result of an add (or of an import part).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Added {
    /// Words that were (or, in a dry run, would be) added.
    pub added: usize,
    /// Words already registered; only their update time changes.
    pub existing: usize,
    /// Nothing was added because the dictionary would exceed its limit.
    pub full: bool,
}

/// One page of a listing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    pub total: usize,
    pub entries: Vec<Entry>,
}

/// Why an edit was not done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    Invalid,
    /// The word to change or delete is not registered.
    Missing,
    /// The new word of an update is already registered.
    Exists,
    Full,
    Busy,
    Unavailable,
}

pub(super) enum PersonalJob {
    List {
        dictionary: String,
        query: String,
        offset: usize,
        limit: usize,
        done: mpsc::SyncSender<Result<Page, EditError>>,
    },
    Add {
        dictionary: String,
        words: Vec<Word>,
        dry_run: bool,
        done: mpsc::SyncSender<Result<Added, EditError>>,
    },
    Update {
        dictionary: String,
        from: Word,
        to: Word,
        done: mpsc::SyncSender<Result<(), EditError>>,
    },
    Delete {
        dictionary: String,
        words: Vec<Word>,
        done: mpsc::SyncSender<Result<usize, EditError>>,
    },
}

impl PersonalJob {
    /// The answer a stopped store gives.
    pub(super) fn refuse(self) {
        match self {
            Self::List { done, .. } => drop(done.send(Err(EditError::Unavailable))),
            Self::Add { done, .. } => drop(done.send(Err(EditError::Unavailable))),
            Self::Update { done, .. } => drop(done.send(Err(EditError::Unavailable))),
            Self::Delete { done, .. } => drop(done.send(Err(EditError::Unavailable))),
        }
    }
}

/// In-memory copy of one personal dictionary: reading -> surfaces.
#[derive(Default)]
pub(super) struct Dictionary {
    pub(super) words: HashMap<String, Vec<String>>,
    pub(super) used: u64,
}

fn ask<T>(
    store: &LearningStore,
    job: impl FnOnce(mpsc::SyncSender<Result<T, EditError>>) -> PersonalJob,
    timeout: Duration,
) -> Result<T, EditError> {
    let (done, wait) = mpsc::sync_channel(1);
    store
        .jobs
        .send(Job::Personal(job(done)))
        .map_err(|_| EditError::Unavailable)?;
    wait.recv_timeout(timeout)
        .map_err(|_| EditError::Unavailable)?
}

impl LearningStore {
    /// Surfaces registered for `reading` in `dictionary`. Memory only.
    pub fn personal_lookup(&self, dictionary: &str, reading: &str) -> PersonalLookup {
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false) {
            return PersonalLookup::Unavailable;
        }
        if !valid_target(dictionary) || !valid_reading(reading) {
            return PersonalLookup::Words(Vec::new());
        }
        memory.clock += 1;
        let clock = memory.clock;
        let Some(entry) = memory.dictionaries.get_mut(dictionary) else {
            drop(memory);
            self.preload_personal(dictionary);
            return PersonalLookup::NotReady;
        };
        entry.used = clock;
        let words = entry.words.get(reading).cloned().unwrap_or_default();
        if !memory.refreshing {
            memory.refreshing = self.jobs.try_send(Job::Refresh).is_ok();
        }
        PersonalLookup::Words(words)
    }

    /// Starts loading a personal dictionary so lookups find it ready.
    pub fn preload_personal(&self, dictionary: &str) {
        if !valid_target(dictionary) {
            return;
        }
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false)
            || memory.dictionaries.contains_key(dictionary)
            || memory.loading_personal.iter().any(|n| n == dictionary)
        {
            return;
        }
        memory.loading_personal.push(dictionary.to_owned());
        drop(memory);
        if self
            .jobs
            .try_send(Job::LoadPersonal(dictionary.to_owned()))
            .is_err()
        {
            self.memory
                .lock()
                .unwrap()
                .loading_personal
                .retain(|n| n != dictionary);
        }
    }

    /// One page of registered words, newest first, optionally only those whose
    /// reading or surface contains `query`.
    pub fn personal_list(
        &self,
        dictionary: &str,
        query: &str,
        offset: usize,
        limit: usize,
        timeout: Duration,
    ) -> Result<Page, EditError> {
        if !valid_target(dictionary)
            || query.chars().count() > MAX_READING_CHARS
            || query.chars().any(char::is_control)
            || !(1..=MAX_LIST_ROWS).contains(&limit)
            || offset > MAX_WORDS_PER_DICTIONARY
        {
            return Err(EditError::Invalid);
        }
        let (dictionary, query) = (dictionary.to_owned(), query.to_owned());
        ask(
            self,
            |done| PersonalJob::List {
                dictionary,
                query,
                offset,
                limit,
                done,
            },
            timeout,
        )
    }

    /// Registers words (all or nothing). With `dry_run`, only counts.
    pub fn personal_add(
        &self,
        dictionary: &str,
        words: Vec<Word>,
        dry_run: bool,
        timeout: Duration,
    ) -> Result<Added, EditError> {
        if !valid_target(dictionary)
            || words.is_empty()
            || words.len() > MAX_WORDS_PER_EDIT
            || !words.iter().all(Word::valid)
        {
            return Err(EditError::Invalid);
        }
        let dictionary = dictionary.to_owned();
        ask(
            self,
            |done| PersonalJob::Add {
                dictionary,
                words,
                dry_run,
                done,
            },
            timeout,
        )
    }

    /// Replaces one word by another in one transaction.
    pub fn personal_update(
        &self,
        dictionary: &str,
        from: Word,
        to: Word,
        timeout: Duration,
    ) -> Result<(), EditError> {
        if !valid_target(dictionary) || !from.valid() || !to.valid() {
            return Err(EditError::Invalid);
        }
        let dictionary = dictionary.to_owned();
        ask(
            self,
            |done| PersonalJob::Update {
                dictionary,
                from,
                to,
                done,
            },
            timeout,
        )
    }

    /// Deletes words; answers how many were registered.
    pub fn personal_delete(
        &self,
        dictionary: &str,
        words: Vec<Word>,
        timeout: Duration,
    ) -> Result<usize, EditError> {
        if !valid_target(dictionary)
            || words.is_empty()
            || words.len() > MAX_WORDS_PER_EDIT
            || !words.iter().all(Word::valid)
        {
            return Err(EditError::Invalid);
        }
        let dictionary = dictionary.to_owned();
        ask(
            self,
            |done| PersonalJob::Delete {
                dictionary,
                words,
                done,
            },
            timeout,
        )
    }
}

impl Worker {
    fn read_personal(&self, dictionary: &str) -> Result<Dictionary, sqlite::Error> {
        let mut words: HashMap<String, Vec<String>> = HashMap::new();
        let mut statement = self.connection.prepare(
            "SELECT reading, surface FROM personal WHERE dictionary = ?1
             ORDER BY created, surface",
        )?;
        statement.bind_text(1, dictionary)?;
        while statement.step()? {
            if let (Some(reading), Some(surface)) = (statement.text(0), statement.text(1)) {
                words.entry(reading).or_default().push(surface);
            }
        }
        Ok(Dictionary { words, used: 0 })
    }

    pub(super) fn install_personal(&self, name: &str, mut dictionary: Dictionary) {
        let mut memory = self.memory.lock().unwrap();
        memory.loading_personal.retain(|n| n != name);
        dictionary.used = memory.clock;
        if !memory.dictionaries.contains_key(name)
            && memory.dictionaries.len() >= super::MAX_LOADED_TARGETS
            && let Some(oldest) = memory
                .dictionaries
                .iter()
                .min_by_key(|(_, d)| d.used)
                .map(|(n, _)| n.clone())
        {
            memory.dictionaries.remove(&oldest);
        }
        memory.dictionaries.insert(name.to_owned(), dictionary);
    }

    pub(super) fn load_personal(&mut self, dictionary: &str) -> Result<(), sqlite::Error> {
        let loaded = self.read_personal(dictionary)?;
        self.install_personal(dictionary, loaded);
        Ok(())
    }

    /// Reloads a dictionary that is in memory (after an edit here or elsewhere).
    pub(super) fn reload_personal(&mut self, dictionary: &str) -> Result<(), sqlite::Error> {
        let loaded = self
            .memory
            .lock()
            .unwrap()
            .dictionaries
            .contains_key(dictionary);
        if loaded {
            self.load_personal(dictionary)?;
        }
        Ok(())
    }

    fn count_words(&self, dictionary: &str) -> Result<usize, sqlite::Error> {
        let mut statement = self
            .connection
            .prepare("SELECT count(*) FROM personal WHERE dictionary = ?1")?;
        statement.bind_text(1, dictionary)?;
        statement.step()?;
        Ok(usize::try_from(statement.int(0).max(0)).unwrap_or(usize::MAX))
    }

    fn exists(&self, dictionary: &str, word: &Word) -> Result<bool, sqlite::Error> {
        let mut statement = self.connection.prepare(
            "SELECT 1 FROM personal WHERE dictionary = ?1 AND reading = ?2 AND surface = ?3",
        )?;
        statement.bind_text(1, dictionary)?;
        statement.bind_text(2, &word.reading)?;
        statement.bind_text(3, &word.surface)?;
        statement.step()
    }

    fn list(
        &self,
        dictionary: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Page, sqlite::Error> {
        // instr() keeps the query literal (no LIKE wildcards).
        let filter =
            "dictionary = ?1 AND (?2 = '' OR instr(reading, ?2) > 0 OR instr(surface, ?2) > 0)";
        let mut total = self
            .connection
            .prepare(&format!("SELECT count(*) FROM personal WHERE {filter}"))?;
        total.bind_text(1, dictionary)?;
        total.bind_text(2, query)?;
        total.step()?;
        let total = usize::try_from(total.int(0).max(0)).unwrap_or(0);
        let mut rows = self.connection.prepare(&format!(
            "SELECT reading, surface, created, updated FROM personal WHERE {filter}
             ORDER BY updated DESC, reading, surface LIMIT ?3 OFFSET ?4"
        ))?;
        rows.bind_text(1, dictionary)?;
        rows.bind_text(2, query)?;
        rows.bind_int(3, i64::try_from(limit).unwrap_or(0))?;
        rows.bind_int(4, i64::try_from(offset).unwrap_or(0))?;
        let mut entries = Vec::new();
        while rows.step()? {
            if let (Some(reading), Some(surface)) = (rows.text(0), rows.text(1)) {
                entries.push(Entry {
                    reading,
                    surface,
                    created: rows.int(2),
                    updated: rows.int(3),
                });
            }
        }
        Ok(Page { total, entries })
    }

    /// Adds `words`, all or none. `full` means the store was left unchanged.
    fn add(
        &mut self,
        dictionary: &str,
        words: &[Word],
        dry_run: bool,
    ) -> Result<Added, sqlite::Error> {
        let at = now();
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let mut seen = std::collections::HashSet::new();
        let mut added = Added::default();
        let mut new = Vec::new();
        for word in words {
            if !seen.insert((&word.reading, &word.surface)) {
                continue;
            }
            if self.exists(dictionary, word)? {
                added.existing += 1;
            } else {
                new.push(word);
            }
        }
        if self.count_words(dictionary)? + new.len() > self.personal_limit {
            self.connection.execute_batch("ROLLBACK")?;
            return Ok(Added {
                full: true,
                ..Added::default()
            });
        }
        added.added = new.len();
        if dry_run {
            self.connection.execute_batch("ROLLBACK")?;
            return Ok(added);
        }
        let mut insert = self.connection.prepare(
            "INSERT INTO personal(dictionary, reading, surface, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(dictionary, reading, surface) DO UPDATE SET updated = excluded.updated",
        )?;
        for word in words {
            insert.reset()?;
            insert.bind_text(1, dictionary)?;
            insert.bind_text(2, &word.reading)?;
            insert.bind_text(3, &word.surface)?;
            insert.bind_int(4, at)?;
            insert.run()?;
        }
        drop(insert);
        self.connection.execute_batch("COMMIT")?;
        self.after_edit(dictionary)?;
        Ok(added)
    }

    fn update(
        &mut self,
        dictionary: &str,
        from: &Word,
        to: &Word,
    ) -> Result<Result<(), EditError>, sqlite::Error> {
        let at = now();
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        if !self.exists(dictionary, from)? {
            self.connection.execute_batch("ROLLBACK")?;
            return Ok(Err(EditError::Missing));
        }
        if from != to && self.exists(dictionary, to)? {
            self.connection.execute_batch("ROLLBACK")?;
            return Ok(Err(EditError::Exists));
        }
        let mut change = self.connection.prepare(
            "UPDATE personal SET reading = ?4, surface = ?5, updated = ?6
             WHERE dictionary = ?1 AND reading = ?2 AND surface = ?3",
        )?;
        change.bind_text(1, dictionary)?;
        change.bind_text(2, &from.reading)?;
        change.bind_text(3, &from.surface)?;
        change.bind_text(4, &to.reading)?;
        change.bind_text(5, &to.surface)?;
        change.bind_int(6, at)?;
        change.run()?;
        drop(change);
        self.connection.execute_batch("COMMIT")?;
        self.after_edit(dictionary)?;
        Ok(Ok(()))
    }

    fn delete(&mut self, dictionary: &str, words: &[Word]) -> Result<usize, sqlite::Error> {
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let mut deleted = 0;
        let mut delete = self.connection.prepare(
            "DELETE FROM personal WHERE dictionary = ?1 AND reading = ?2 AND surface = ?3",
        )?;
        for word in words {
            delete.reset()?;
            delete.bind_text(1, dictionary)?;
            delete.bind_text(2, &word.reading)?;
            delete.bind_text(3, &word.surface)?;
            delete.run()?;
            deleted += usize::try_from(self.connection.changes()).unwrap_or(0);
        }
        drop(delete);
        self.connection.execute_batch("COMMIT")?;
        self.after_edit(dictionary)?;
        Ok(deleted)
    }

    /// Our own edit changed the file: refresh the copy, and do not treat the
    /// change as another Host's on the next refresh.
    fn after_edit(&mut self, dictionary: &str) -> Result<(), sqlite::Error> {
        self.data_version = self.connection.query_i64("PRAGMA data_version")?;
        self.reload_personal(dictionary)
    }

    /// Runs one Editor request. Returns false when the store must stop.
    pub(super) fn personal(&mut self, job: PersonalJob) -> bool {
        fn answer<T>(result: Result<Option<T>, ()>) -> Result<T, EditError> {
            match result {
                Ok(Some(value)) => Ok(value),
                Ok(None) => Err(EditError::Busy),
                Err(()) => Err(EditError::Unavailable),
            }
        }
        match job {
            PersonalJob::List {
                dictionary,
                query,
                offset,
                limit,
                done,
            } => {
                let result = self.guard(|w| w.list(&dictionary, &query, offset, limit));
                let ok = result.is_ok();
                let _ = done.send(answer(result));
                ok
            }
            PersonalJob::Add {
                dictionary,
                words,
                dry_run,
                done,
            } => {
                let result = self.guard(|w| w.add(&dictionary, &words, dry_run));
                let ok = result.is_ok();
                let _ = done.send(answer(result).and_then(|added| {
                    if added.full {
                        Err(EditError::Full)
                    } else {
                        Ok(added)
                    }
                }));
                ok
            }
            PersonalJob::Update {
                dictionary,
                from,
                to,
                done,
            } => {
                let result = self.guard(|w| w.update(&dictionary, &from, &to));
                let ok = result.is_ok();
                let _ = done.send(answer(result).and_then(|inner| inner));
                ok
            }
            PersonalJob::Delete {
                dictionary,
                words,
                done,
            } => {
                let result = self.guard(|w| w.delete(&dictionary, &words));
                let ok = result.is_ok();
                let _ = done.send(answer(result));
                ok
            }
        }
    }
}
