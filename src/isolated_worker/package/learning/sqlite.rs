//! Minimal binding to the SQLite that ships with Windows (`winsqlite3.dll`).
//!
//! The project toolchain has no C compiler, so SQLite is not built from source.
//! The system copy is loaded from System32 only (no search path, no planted DLL)
//! and only the handful of entry points the learning store needs are resolved.
//! Every connection is used by one thread (`SQLITE_OPEN_NOMUTEX`).
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr,
    sync::OnceLock,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_NOMUTEX: c_int = 0x0000_8000;
/// `SQLITE_TRANSIENT`: SQLite copies bound text before `bind` returns.
const SQLITE_TRANSIENT: isize = -1;

type Db = *mut c_void;
type Stmt = *mut c_void;

struct Library {
    open_v2: unsafe extern "system" fn(*const c_char, *mut Db, c_int, *const c_char) -> c_int,
    close_v2: unsafe extern "system" fn(Db) -> c_int,
    exec: unsafe extern "system" fn(
        Db,
        *const c_char,
        *const c_void,
        *mut c_void,
        *mut *mut c_char,
    ) -> c_int,
    errmsg: unsafe extern "system" fn(Db) -> *const c_char,
    busy_timeout: unsafe extern "system" fn(Db, c_int) -> c_int,
    changes: unsafe extern "system" fn(Db) -> c_int,
    prepare_v2:
        unsafe extern "system" fn(Db, *const c_char, c_int, *mut Stmt, *mut *const c_char) -> c_int,
    finalize: unsafe extern "system" fn(Stmt) -> c_int,
    reset: unsafe extern "system" fn(Stmt) -> c_int,
    step: unsafe extern "system" fn(Stmt) -> c_int,
    bind_text: unsafe extern "system" fn(Stmt, c_int, *const c_char, c_int, isize) -> c_int,
    bind_int64: unsafe extern "system" fn(Stmt, c_int, i64) -> c_int,
    column_int64: unsafe extern "system" fn(Stmt, c_int) -> i64,
    column_text: unsafe extern "system" fn(Stmt, c_int) -> *const u8,
    column_bytes: unsafe extern "system" fn(Stmt, c_int) -> c_int,
}

fn library() -> Result<&'static Library, Error> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(load)
        .as_ref()
        .ok_or_else(|| Error::new(-1, "winsqlite3.dll is unavailable"))
}

// Each target type is the `Library` field the macro result is assigned to.
#[allow(clippy::missing_transmute_annotations)]
fn load() -> Option<Library> {
    let name: Vec<u16> = "winsqlite3.dll\0".encode_utf16().collect();
    // System32 only. The module is never freed: the resolved pointers live for the process.
    let module =
        unsafe { LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return None;
    }
    macro_rules! resolve {
        ($name:literal) => {{
            let address = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) }?;
            // SAFETY: the declared signature matches the documented SQLite C API.
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(address) }
        }};
    }
    Some(Library {
        open_v2: resolve!("sqlite3_open_v2"),
        close_v2: resolve!("sqlite3_close_v2"),
        exec: resolve!("sqlite3_exec"),
        errmsg: resolve!("sqlite3_errmsg"),
        busy_timeout: resolve!("sqlite3_busy_timeout"),
        changes: resolve!("sqlite3_changes"),
        prepare_v2: resolve!("sqlite3_prepare_v2"),
        finalize: resolve!("sqlite3_finalize"),
        reset: resolve!("sqlite3_reset"),
        step: resolve!("sqlite3_step"),
        bind_text: resolve!("sqlite3_bind_text"),
        bind_int64: resolve!("sqlite3_bind_int64"),
        column_int64: resolve!("sqlite3_column_int64"),
        column_text: resolve!("sqlite3_column_text"),
        column_bytes: resolve!("sqlite3_column_bytes"),
    })
}

/// A SQLite result code with the connection's message.
#[derive(Debug, Clone)]
pub struct Error {
    pub code: c_int,
    pub message: String,
}

impl Error {
    fn new(code: c_int, message: &str) -> Self {
        Self {
            code,
            message: message.to_owned(),
        }
    }
    /// The primary result code (`SQLITE_CORRUPT` = 11, `SQLITE_NOTADB` = 26, ...).
    pub fn primary(&self) -> c_int {
        self.code & 0xff
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "sqlite {}: {}", self.code, self.message)
    }
}

/// One connection, used by exactly one thread.
pub struct Connection {
    library: &'static Library,
    db: Db,
}

// The handle moves to the store thread once and is never shared.
unsafe impl Send for Connection {}

impl Connection {
    pub fn open(path: &std::path::Path) -> Result<Self, Error> {
        let library = library()?;
        let path = path
            .to_str()
            .and_then(|path| CString::new(path).ok())
            .ok_or_else(|| Error::new(-1, "learning store path is not valid UTF-8"))?;
        let mut db = ptr::null_mut();
        let code = unsafe {
            (library.open_v2)(
                path.as_ptr(),
                &mut db,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NOMUTEX,
                ptr::null(),
            )
        };
        let connection = Self { library, db };
        if code != SQLITE_OK {
            return Err(connection.error(code));
        }
        unsafe { (library.busy_timeout)(db, 2_000) };
        Ok(connection)
    }

    fn error(&self, code: c_int) -> Error {
        let message = if self.db.is_null() {
            "cannot open the learning store".to_owned()
        } else {
            unsafe { CStr::from_ptr((self.library.errmsg)(self.db)) }
                .to_string_lossy()
                .into_owned()
        };
        Error { code, message }
    }

    /// Runs statements that take no parameters and return no rows that matter.
    pub fn execute_batch(&self, sql: &str) -> Result<(), Error> {
        let sql = CString::new(sql).map_err(|_| Error::new(-1, "SQL contains NUL"))?;
        let code = unsafe {
            (self.library.exec)(
                self.db,
                sql.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if code == SQLITE_OK {
            Ok(())
        } else {
            Err(self.error(code))
        }
    }

    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>, Error> {
        let sql = CString::new(sql).map_err(|_| Error::new(-1, "SQL contains NUL"))?;
        let mut statement = ptr::null_mut();
        let code = unsafe {
            (self.library.prepare_v2)(self.db, sql.as_ptr(), -1, &mut statement, ptr::null_mut())
        };
        if code != SQLITE_OK || statement.is_null() {
            return Err(self.error(code));
        }
        Ok(Statement {
            connection: self,
            statement,
        })
    }

    /// Rows changed by the most recent INSERT, UPDATE or DELETE.
    pub fn changes(&self) -> i64 {
        i64::from(unsafe { (self.library.changes)(self.db) })
    }

    /// A single integer from a query such as `PRAGMA data_version`.
    pub fn query_i64(&self, sql: &str) -> Result<i64, Error> {
        let mut statement = self.prepare(sql)?;
        if statement.step()? {
            Ok(statement.int(0))
        } else {
            Err(Error::new(-1, "query returned no row"))
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe { (self.library.close_v2)(self.db) };
        }
    }
}

/// A prepared statement; finalized when dropped.
pub struct Statement<'a> {
    connection: &'a Connection,
    statement: Stmt,
}

impl Statement<'_> {
    fn check(&self, code: c_int) -> Result<(), Error> {
        if code == SQLITE_OK {
            Ok(())
        } else {
            Err(self.connection.error(code))
        }
    }

    /// Binds text to a 1-based parameter.
    pub fn bind_text(&mut self, index: c_int, value: &str) -> Result<(), Error> {
        let length = c_int::try_from(value.len()).map_err(|_| Error::new(18, "text too long"))?;
        let code = unsafe {
            (self.connection.library.bind_text)(
                self.statement,
                index,
                value.as_ptr().cast(),
                length,
                SQLITE_TRANSIENT,
            )
        };
        self.check(code)
    }

    pub fn bind_int(&mut self, index: c_int, value: i64) -> Result<(), Error> {
        let code = unsafe { (self.connection.library.bind_int64)(self.statement, index, value) };
        self.check(code)
    }

    /// Advances one row: `true` when a row is available, `false` when done.
    pub fn step(&mut self) -> Result<bool, Error> {
        match unsafe { (self.connection.library.step)(self.statement) } {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            code => Err(self.connection.error(code)),
        }
    }

    /// Runs a statement to completion.
    pub fn run(&mut self) -> Result<(), Error> {
        while self.step()? {}
        Ok(())
    }

    /// Makes a finished statement ready to run again (bindings are kept).
    pub fn reset(&mut self) -> Result<(), Error> {
        let code = unsafe { (self.connection.library.reset)(self.statement) };
        self.check(code)
    }

    pub fn int(&self, column: c_int) -> i64 {
        unsafe { (self.connection.library.column_int64)(self.statement, column) }
    }

    /// Text of a column; invalid UTF-8 is treated as damage by the caller.
    pub fn text(&self, column: c_int) -> Option<String> {
        let library = self.connection.library;
        let text = unsafe { (library.column_text)(self.statement, column) };
        if text.is_null() {
            return None;
        }
        let length =
            usize::try_from(unsafe { (library.column_bytes)(self.statement, column) }).ok()?;
        let bytes = unsafe { std::slice::from_raw_parts(text, length) };
        String::from_utf8(bytes.to_vec()).ok()
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe { (self.connection.library.finalize)(self.statement) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_sqlite_round_trips_text_and_integers() {
        let root = std::env::temp_dir().join(format!(
            "diyime-sqlite-{}",
            crate::isolated_worker::package::manager::nonce().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        {
            let connection = Connection::open(&root.join("t.sqlite")).unwrap();
            connection
                .execute_batch("CREATE TABLE t(a TEXT NOT NULL, b INTEGER NOT NULL);")
                .unwrap();
            let mut insert = connection.prepare("INSERT INTO t VALUES (?1, ?2)").unwrap();
            insert.bind_text(1, "こうすい").unwrap();
            insert.bind_int(2, 42).unwrap();
            insert.run().unwrap();
            drop(insert);
            assert_eq!(connection.changes(), 1);
            let mut select = connection.prepare("SELECT a, b FROM t").unwrap();
            assert!(select.step().unwrap());
            assert_eq!(select.text(0).as_deref(), Some("こうすい"));
            assert_eq!(select.int(1), 42);
            assert!(!select.step().unwrap());
            drop(select);
            let error = connection
                .execute_batch("SELECT * FROM missing")
                .unwrap_err();
            assert_eq!(error.primary(), 1);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
