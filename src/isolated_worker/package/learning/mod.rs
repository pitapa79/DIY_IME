//! Host-side store for dictionary learning (#404 / #415).
//!
//! What is kept: per learning target, how many times a reading was committed
//! as a surface, when it was last used and its order of use, plus recent commit ids so the same
//! commit is never counted twice. No sentences, context, keystrokes or app names.
//!
//! Disk work happens only on the store thread. `lookup` reads an in-memory copy
//! and `record` only queues, so typing and committing never wait on the disk.
//! A write becomes visible to lookups after the store thread commits it
//! ("from the next conversion"). If the store cannot be opened or is damaged,
//! learning stops and conversions keep their normal order.
//!
//! The same file also keeps the personal dictionary (#418, [`personal`]): words
//! the user registered in the Editor, in their own table (schema version 2),
//! and its manual adjustments (#419, [`adjust`]: weights and "do not show", in
//! their own table since schema version 3).
//!
//! Erasing a target raises its generation inside the same transaction. A write
//! carries the generation its Host saw when it was queued and is dropped if the
//! generation changed, so erased data never comes back, also when another Host
//! process queued the write before the erase.
mod adjust;
mod personal;
mod sqlite;

pub use adjust::{
    AdjustEntry, AdjustLookup, AdjustPage, AdjustSet, Adjustment, MAX_ADJUST_LIST_ROWS,
    MAX_ADJUSTMENTS_PER_DICTIONARY,
};

pub use personal::{
    Added, EditError, Entry, MAX_LIST_ROWS, MAX_WORDS_PER_DICTIONARY, MAX_WORDS_PER_EDIT, Page,
    PersonalLookup, Word, valid_reading, valid_surface,
};

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Longest reading or surface, in UTF-16 units (same limit as `ime-host::learning`).
pub const MAX_TEXT_UTF16: usize = 256;
/// Longest learning target name, in characters.
pub const MAX_TARGET_CHARS: usize = 64;
/// Pairs kept per learning target; the least recently used go first.
pub const MAX_PAIRS_PER_TARGET: usize = 10_000;
/// Commit ids are kept this long to reject the same commit sent twice.
const COMMIT_ID_DAYS: i64 = 30;
/// Queued work beyond this is dropped (the committed text itself is unaffected).
const QUEUE: usize = 64;
/// Targets kept in memory at once.
const MAX_LOADED_TARGETS: usize = 16;
/// 1: learning (#415). 2: personal dictionary table added (#418).
const SCHEMA_VERSION: i64 = 3;
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);

/// Whether a learning target name is acceptable: 1 to 64 characters, no control characters.
pub fn valid_target(target: &str) -> bool {
    let count = target.chars().count();
    (1..=MAX_TARGET_CHARS).contains(&count) && !target.chars().any(char::is_control)
}

fn valid_text(text: &str) -> bool {
    !text.is_empty()
        && text.encode_utf16().count() <= MAX_TEXT_UTF16
        && !text.chars().any(char::is_control)
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// One committed pair to count once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Unique per commit; a second record with the same id is ignored.
    pub id: String,
    pub target: String,
    pub reading: String,
    pub surface: String,
}

/// What a lookup could answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// Counts for each asked surface, in the same order (0 when never committed).
    Counts(Vec<u32>),
    /// The target is still loading; use the normal order this time.
    NotReady,
    /// Learning is off for this Host (store missing, damaged or unavailable).
    Unavailable,
}

/// Why `record` did not queue a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Invalid,
    /// The target has not been looked up yet, so its generation is unknown.
    NotLoaded,
    Full,
    Unavailable,
}

#[derive(Default)]
struct Target {
    generation: i64,
    /// reading -> surface -> count
    counts: HashMap<String, HashMap<String, u32>>,
    used: u64,
}

#[derive(Default)]
struct Memory {
    /// `None` until the store thread finished opening; `Some(false)` when learning is off.
    available: Option<bool>,
    targets: HashMap<String, Target>,
    loading: Vec<String>,
    /// A refresh is already queued; lookups do not queue another.
    refreshing: bool,
    clock: u64,
    /// Personal dictionaries in memory (#418).
    dictionaries: HashMap<String, personal::Dictionary>,
    loading_personal: Vec<String>,
    /// Personal-dictionary adjustments in memory (#419).
    adjustments: HashMap<String, adjust::Table>,
    loading_adjust: Vec<String>,
}

enum Job {
    Load(String),
    Refresh,
    Write(Record, i64),
    Erase(String, SyncSender<Result<(), String>>),
    Flush(SyncSender<()>),
    LoadPersonal(String),
    Personal(personal::PersonalJob),
    LoadAdjust(String),
    Adjust(adjust::AdjustJob),
    #[cfg(test)]
    Prune(i64),
}

/// Shared handle used by the learning nodes and the Host commit operation.
#[derive(Clone)]
pub struct LearningStore {
    memory: Arc<Mutex<Memory>>,
    jobs: SyncSender<Job>,
}

impl LearningStore {
    /// The store file under the Host data root.
    pub fn path_in(data_root: &Path) -> PathBuf {
        data_root.join("learning").join("learning.sqlite")
    }

    /// Starts the store thread. Opening happens there, never on the caller.
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_limits(path, MAX_PAIRS_PER_TARGET, MAX_WORDS_PER_DICTIONARY)
    }

    #[cfg(test)]
    fn open_with_limit(path: PathBuf, limit: usize) -> Self {
        Self::open_with_limits(path, limit, MAX_WORDS_PER_DICTIONARY)
    }

    fn open_with_limits(path: PathBuf, limit: usize, personal_limit: usize) -> Self {
        let memory = Arc::new(Mutex::new(Memory::default()));
        let (jobs, receiver) = mpsc::sync_channel(QUEUE);
        let shared = memory.clone();
        let spawned = thread::Builder::new()
            .name("diy-ime-learning".into())
            .spawn(move || Worker::run(path, (limit, personal_limit), shared, receiver));
        if spawned.is_err() {
            memory.lock().unwrap().available = Some(false);
        }
        Self { memory, jobs }
    }

    /// Counts for `surfaces` read as `reading` in `target`. Memory only.
    pub fn lookup(&self, target: &str, reading: &str, surfaces: &[&str]) -> Lookup {
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false) {
            return Lookup::Unavailable;
        }
        if !valid_target(target) || !valid_text(reading) {
            return Lookup::Counts(vec![0; surfaces.len()]);
        }
        memory.clock += 1;
        let clock = memory.clock;
        let Some(entry) = memory.targets.get_mut(target) else {
            if !memory.loading.iter().any(|name| name == target) {
                memory.loading.push(target.to_owned());
                drop(memory);
                if self.jobs.try_send(Job::Load(target.to_owned())).is_err() {
                    self.memory
                        .lock()
                        .unwrap()
                        .loading
                        .retain(|name| name != target);
                }
            }
            return Lookup::NotReady;
        };
        entry.used = clock;
        let counts = entry.counts.get(reading);
        let answer = surfaces
            .iter()
            .map(|surface| {
                counts
                    .and_then(|counts| counts.get(*surface))
                    .copied()
                    .unwrap_or(0)
            })
            .collect();
        // Another Host may have written since: check in the background for the next lookup.
        if !memory.refreshing {
            memory.refreshing = self.jobs.try_send(Job::Refresh).is_ok();
        }
        Lookup::Counts(answer)
    }

    /// Every (surface, count) saved under each of `readings` in `target` (#425,
    /// search bias). Memory only; `None` while loading or when learning is off.
    /// Surfaces of one reading come in a fixed order (most counted first, then by text).
    pub fn spans(&self, target: &str, readings: &[&str]) -> Option<Vec<Vec<(String, u32)>>> {
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false) || !valid_target(target) {
            return None;
        }
        memory.clock += 1;
        let clock = memory.clock;
        let Some(entry) = memory.targets.get_mut(target) else {
            drop(memory);
            self.preload(target);
            return None;
        };
        entry.used = clock;
        let answer = readings
            .iter()
            .map(|reading| {
                let mut row: Vec<(String, u32)> = entry
                    .counts
                    .get(*reading)
                    .map(|row| {
                        row.iter()
                            .filter(|(_, count)| **count > 0)
                            .map(|(surface, count)| (surface.clone(), *count))
                            .collect()
                    })
                    .unwrap_or_default();
                row.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                row
            })
            .collect();
        if !memory.refreshing {
            memory.refreshing = self.jobs.try_send(Job::Refresh).is_ok();
        }
        Some(answer)
    }

    /// Starts loading `target` so the first commit or lookup finds it ready.
    pub fn preload(&self, target: &str) {
        if !valid_target(target) {
            return;
        }
        let mut memory = self.memory.lock().unwrap();
        if memory.available == Some(false)
            || memory.targets.contains_key(target)
            || memory.loading.iter().any(|name| name == target)
        {
            return;
        }
        memory.loading.push(target.to_owned());
        drop(memory);
        if self.jobs.try_send(Job::Load(target.to_owned())).is_err() {
            self.memory
                .lock()
                .unwrap()
                .loading
                .retain(|name| name != target);
        }
    }

    /// Queues one count. Never waits on the disk.
    pub fn record(&self, record: Record) -> Result<(), Refused> {
        if !valid_id(&record.id)
            || !valid_target(&record.target)
            || !valid_text(&record.reading)
            || !valid_text(&record.surface)
        {
            return Err(Refused::Invalid);
        }
        let generation = {
            let memory = self.memory.lock().unwrap();
            if memory.available == Some(false) {
                return Err(Refused::Unavailable);
            }
            match memory.targets.get(&record.target) {
                Some(target) => target.generation,
                None => return Err(Refused::NotLoaded),
            }
        };
        match self.jobs.try_send(Job::Write(record, generation)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(Refused::Full),
            Err(TrySendError::Disconnected(_)) => Err(Refused::Unavailable),
        }
    }

    /// Erases everything learned in `target`, including writes still queued.
    /// Waits for the store thread; not for the typing path.
    pub fn erase(&self, target: &str, timeout: Duration) -> Result<(), String> {
        if !valid_target(target) {
            return Err("invalid learning target".into());
        }
        let (done, wait) = mpsc::sync_channel(1);
        self.jobs
            .send(Job::Erase(target.to_owned(), done))
            .map_err(|_| "learning store is closed".to_owned())?;
        wait.recv_timeout(timeout)
            .map_err(|_| "learning store did not answer".to_owned())?
    }

    /// Waits until everything queued so far has been handled.
    pub fn flush(&self, timeout: Duration) -> bool {
        let (done, wait) = mpsc::sync_channel(1);
        self.jobs.send(Job::Flush(done)).is_ok() && wait.recv_timeout(timeout).is_ok()
    }

    /// Whether the store opened and is usable (`None` while still opening).
    pub fn available(&self) -> Option<bool> {
        self.memory.lock().unwrap().available
    }
}

struct Worker {
    connection: sqlite::Connection,
    memory: Arc<Mutex<Memory>>,
    limit: usize,
    personal_limit: usize,
    data_version: i64,
}

impl Worker {
    fn run(path: PathBuf, limits: (usize, usize), memory: Arc<Mutex<Memory>>, jobs: Receiver<Job>) {
        let Some(mut worker) = Self::open(&path, limits, memory.clone()) else {
            Self::stopped(&memory, jobs);
            return;
        };
        memory.lock().unwrap().available = Some(true);
        // None = prune now. (Subtracting an hour from `Instant::now()` panics
        // on a machine that started less than an hour ago.)
        let mut pruned: Option<Instant> = None;
        loop {
            if pruned.is_none_or(|at| at.elapsed() >= PRUNE_EVERY) {
                pruned = Some(Instant::now());
                if worker.guard(|worker| worker.prune(now())).is_err() {
                    break;
                }
            }
            let job = match jobs.recv_timeout(PRUNE_EVERY) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let ok = match job {
                Job::Load(target) => match worker.guard(|worker| worker.load(&target)) {
                    Ok(Some(())) => true,
                    Ok(None) => {
                        // Busy: let a later lookup ask again.
                        memory
                            .lock()
                            .unwrap()
                            .loading
                            .retain(|name| name != &target);
                        true
                    }
                    Err(()) => false,
                },
                Job::Refresh => {
                    memory.lock().unwrap().refreshing = false;
                    worker.guard(Worker::refresh).is_ok()
                }
                Job::Write(record, generation) => worker
                    .guard(|worker| worker.write(&record, generation))
                    .is_ok(),
                Job::Erase(target, done) => {
                    let result = worker.guard(|worker| worker.erase(&target));
                    let _ = done.send(match result {
                        Ok(Some(())) => Ok(()),
                        Ok(None) => Err("learning store is busy".to_owned()),
                        Err(()) => Err("learning store failed".to_owned()),
                    });
                    result.is_ok()
                }
                Job::Flush(done) => {
                    let _ = done.send(());
                    true
                }
                Job::LoadPersonal(name) => match worker.guard(|w| w.load_personal(&name)) {
                    Ok(Some(())) => true,
                    Ok(None) => {
                        memory
                            .lock()
                            .unwrap()
                            .loading_personal
                            .retain(|n| n != &name);
                        true
                    }
                    Err(()) => false,
                },
                Job::Personal(job) => worker.personal(job),
                Job::LoadAdjust(name) => match worker.guard(|w| w.load_adjustments(&name)) {
                    Ok(Some(())) => true,
                    Ok(None) => {
                        memory.lock().unwrap().loading_adjust.retain(|n| n != &name);
                        true
                    }
                    Err(()) => false,
                },
                Job::Adjust(job) => worker.adjust(job),
                #[cfg(test)]
                Job::Prune(at) => worker.guard(|worker| worker.prune(at)).is_ok(),
            };
            if !ok {
                break;
            }
        }
        Self::stopped(&memory, jobs);
    }

    /// Learning is off for this Host: drop the cache and keep answering waiters
    /// so callers never hang.
    fn stopped(memory: &Mutex<Memory>, jobs: Receiver<Job>) {
        let mut state = memory.lock().unwrap();
        state.available = Some(false);
        state.targets.clear();
        state.loading.clear();
        state.dictionaries.clear();
        state.loading_personal.clear();
        state.adjustments.clear();
        state.loading_adjust.clear();
        drop(state);
        for job in jobs {
            match job {
                Job::Erase(_, done) => {
                    let _ = done.send(Err("learning store is unavailable".into()));
                }
                Job::Flush(done) => {
                    let _ = done.send(());
                }
                Job::Personal(job) => job.refuse(),
                Job::Adjust(job) => job.refuse(),
                _ => {}
            }
        }
    }

    fn open(path: &Path, limits: (usize, usize), memory: Arc<Mutex<Memory>>) -> Option<Self> {
        for _ in 0..20 {
            match Self::try_open(path, limits, memory.clone()) {
                Ok(worker) => return Some(worker),
                Err(Some(error)) if matches!(error.primary(), 5 | 6) => {
                    thread::sleep(Duration::from_millis(100));
                }
                Err(_) => return None,
            }
        }
        None
    }

    fn try_open(
        path: &Path,
        (limit, personal_limit): (usize, usize),
        memory: Arc<Mutex<Memory>>,
    ) -> Result<Self, Option<sqlite::Error>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| None)?;
        }
        let connection = sqlite::Connection::open(path).map_err(Some)?;
        let version = connection.query_i64("PRAGMA user_version").map_err(Some)?;
        if version > SCHEMA_VERSION {
            // Written by a newer DIY IME: leave it untouched.
            return Err(None);
        }
        let healthy = {
            let mut check = connection.prepare("PRAGMA quick_check").map_err(Some)?;
            if check.step().map_err(Some)? {
                check.text(0)
            } else {
                None
            }
        };
        if healthy.as_deref() != Some("ok") {
            return Err(None);
        }
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS targets(
                   target TEXT PRIMARY KEY NOT NULL,
                   generation INTEGER NOT NULL) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS pairs(
                   target TEXT NOT NULL,
                   reading TEXT NOT NULL,
                   surface TEXT NOT NULL,
                   count INTEGER NOT NULL,
                   last_used INTEGER NOT NULL,
                   touched INTEGER NOT NULL,
                   PRIMARY KEY(target, reading, surface)) WITHOUT ROWID;
                 CREATE INDEX IF NOT EXISTS pairs_age ON pairs(target, touched);
                 CREATE TABLE IF NOT EXISTS commits(
                   id TEXT PRIMARY KEY NOT NULL,
                   at INTEGER NOT NULL) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS personal(
                   dictionary TEXT NOT NULL,
                   reading TEXT NOT NULL,
                   surface TEXT NOT NULL,
                   created INTEGER NOT NULL,
                   updated INTEGER NOT NULL,
                   PRIMARY KEY(dictionary, reading, surface)) WITHOUT ROWID;
                 CREATE INDEX IF NOT EXISTS personal_updated ON personal(dictionary, updated);
                 CREATE TABLE IF NOT EXISTS personal_adjust(
                   dictionary TEXT NOT NULL,
                   reading TEXT NOT NULL,
                   surface TEXT NOT NULL,
                   weight INTEGER NOT NULL,
                   suppressed INTEGER NOT NULL,
                   updated INTEGER NOT NULL,
                   PRIMARY KEY(dictionary, reading, surface)) WITHOUT ROWID;
                 CREATE INDEX IF NOT EXISTS personal_adjust_updated
                   ON personal_adjust(dictionary, updated);
                 PRAGMA user_version=3;
                 COMMIT;",
            )
            .map_err(|error| {
                let _ = connection.execute_batch("ROLLBACK");
                Some(error)
            })?;
        let data_version = connection.query_i64("PRAGMA data_version").map_err(Some)?;
        Ok(Self {
            connection,
            memory,
            limit,
            personal_limit,
            data_version,
        })
    }

    /// Runs one step. `Ok(None)`: the file was busy (another Host held it past
    /// the timeout), so only this job is skipped. `Err`: damaged or failing, so
    /// learning stops for this Host.
    fn guard<T>(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<T, sqlite::Error>,
    ) -> Result<Option<T>, ()> {
        match step(self) {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK");
                if matches!(error.primary(), 5 | 6) {
                    Ok(None)
                } else {
                    Err(())
                }
            }
        }
    }

    fn generation(&self, target: &str) -> Result<i64, sqlite::Error> {
        let mut statement = self
            .connection
            .prepare("SELECT generation FROM targets WHERE target = ?1")?;
        statement.bind_text(1, target)?;
        Ok(if statement.step()? {
            statement.int(0)
        } else {
            0
        })
    }

    fn read_target(&self, target: &str) -> Result<Target, sqlite::Error> {
        self.connection.execute_batch("BEGIN")?;
        let generation = self.generation(target)?;
        let mut counts: HashMap<String, HashMap<String, u32>> = HashMap::new();
        let mut statement = self
            .connection
            .prepare("SELECT reading, surface, count FROM pairs WHERE target = ?1")?;
        statement.bind_text(1, target)?;
        while statement.step()? {
            let (Some(reading), Some(surface)) = (statement.text(0), statement.text(1)) else {
                continue;
            };
            let count = u32::try_from(statement.int(2).max(0)).unwrap_or(u32::MAX);
            counts.entry(reading).or_default().insert(surface, count);
        }
        drop(statement);
        self.connection.execute_batch("COMMIT")?;
        Ok(Target {
            generation,
            counts,
            used: 0,
        })
    }

    fn install(&self, name: &str, mut target: Target) {
        let mut memory = self.memory.lock().unwrap();
        memory.loading.retain(|loading| loading != name);
        target.used = memory.clock;
        if !memory.targets.contains_key(name)
            && memory.targets.len() >= MAX_LOADED_TARGETS
            && let Some(oldest) = memory
                .targets
                .iter()
                .min_by_key(|(_, target)| target.used)
                .map(|(name, _)| name.clone())
        {
            memory.targets.remove(&oldest);
        }
        memory.targets.insert(name.to_owned(), target);
    }

    fn load(&mut self, target: &str) -> Result<(), sqlite::Error> {
        let loaded = self.read_target(target)?;
        self.install(target, loaded);
        Ok(())
    }

    /// Reloads loaded targets when another connection changed the file.
    fn refresh(&mut self) -> Result<(), sqlite::Error> {
        let version = self.connection.query_i64("PRAGMA data_version")?;
        if version == self.data_version {
            return Ok(());
        }
        self.data_version = version;
        let names: Vec<String> = self
            .memory
            .lock()
            .unwrap()
            .targets
            .keys()
            .cloned()
            .collect();
        for name in names {
            let loaded = self.read_target(&name)?;
            self.install(&name, loaded);
        }
        let dictionaries: Vec<String> = self
            .memory
            .lock()
            .unwrap()
            .dictionaries
            .keys()
            .cloned()
            .collect();
        for name in dictionaries {
            self.load_personal(&name)?;
        }
        self.refresh_adjustments()
    }

    fn write(&mut self, record: &Record, generation: i64) -> Result<(), sqlite::Error> {
        let at = now();
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        if self.generation(&record.target)? != generation {
            // Erased since this write was queued (here or in another Host).
            self.connection.execute_batch("ROLLBACK")?;
            let loaded = self.read_target(&record.target)?;
            self.install(&record.target, loaded);
            return Ok(());
        }
        let mut seen = self
            .connection
            .prepare("INSERT OR IGNORE INTO commits(id, at) VALUES (?1, ?2)")?;
        seen.bind_text(1, &record.id)?;
        seen.bind_int(2, at)?;
        seen.run()?;
        drop(seen);
        if self.connection.changes() == 0 {
            // The same commit was counted before.
            return self.connection.execute_batch("ROLLBACK");
        }
        let mut count = self.connection.prepare(
            "INSERT INTO pairs(target, reading, surface, count, last_used, touched)
             VALUES (?1, ?2, ?3, 1, ?4,
               (SELECT coalesce(max(touched), 0) + 1 FROM pairs WHERE target = ?1))
             ON CONFLICT(target, reading, surface)
             DO UPDATE SET count = min(count + 1, 2147483647),
               last_used = excluded.last_used, touched = excluded.touched",
        )?;
        count.bind_text(1, &record.target)?;
        count.bind_text(2, &record.reading)?;
        count.bind_text(3, &record.surface)?;
        count.bind_int(4, at)?;
        count.run()?;
        drop(count);
        let mut trim = self.connection.prepare(
            "DELETE FROM pairs WHERE target = ?1 AND (reading, surface) IN (
               SELECT reading, surface FROM pairs WHERE target = ?1
               ORDER BY touched DESC LIMIT -1 OFFSET ?2)",
        )?;
        trim.bind_text(1, &record.target)?;
        trim.bind_int(2, i64::try_from(self.limit).unwrap_or(i64::MAX))?;
        trim.run()?;
        drop(trim);
        let trimmed = self.connection.changes() > 0;
        self.connection.execute_batch("COMMIT")?;
        if trimmed {
            let loaded = self.read_target(&record.target)?;
            self.install(&record.target, loaded);
        } else {
            let mut memory = self.memory.lock().unwrap();
            if let Some(target) = memory.targets.get_mut(&record.target) {
                let count = target
                    .counts
                    .entry(record.reading.clone())
                    .or_default()
                    .entry(record.surface.clone())
                    .or_default();
                *count = count.saturating_add(1);
            }
        }
        Ok(())
    }

    fn erase(&mut self, target: &str) -> Result<(), sqlite::Error> {
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let generation = self.generation(target)?.saturating_add(1);
        let mut delete = self
            .connection
            .prepare("DELETE FROM pairs WHERE target = ?1")?;
        delete.bind_text(1, target)?;
        delete.run()?;
        drop(delete);
        let mut raise = self.connection.prepare(
            "INSERT INTO targets(target, generation) VALUES (?1, ?2)
             ON CONFLICT(target) DO UPDATE SET generation = excluded.generation",
        )?;
        raise.bind_text(1, target)?;
        raise.bind_int(2, generation)?;
        raise.run()?;
        drop(raise);
        self.connection.execute_batch("COMMIT")?;
        // Writes still queued carry the old generation and are dropped when reached.
        self.install(
            target,
            Target {
                generation,
                ..Target::default()
            },
        );
        Ok(())
    }

    fn prune(&mut self, at: i64) -> Result<(), sqlite::Error> {
        let mut statement = self
            .connection
            .prepare("DELETE FROM commits WHERE at < ?1")?;
        statement.bind_int(1, at.saturating_sub(COMMIT_ID_DAYS * 24 * 60 * 60))?;
        statement.run()
    }
}

/// Counts by surface, for tests and diagnostics.
#[cfg(test)]
fn snapshot(
    store: &LearningStore,
    target: &str,
) -> std::collections::BTreeMap<(String, String), u32> {
    let memory = store.memory.lock().unwrap();
    memory
        .targets
        .get(target)
        .map(|target| {
            target
                .counts
                .iter()
                .flat_map(|(reading, surfaces)| {
                    surfaces
                        .iter()
                        .map(move |(surface, count)| ((reading.clone(), surface.clone()), *count))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
