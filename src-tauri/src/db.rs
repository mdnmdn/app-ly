use crate::commands::ShellState;
use rusqlite::{types::ValueRef, Connection, Row, ToSql};
use serde::Serialize;
use serde_json::{Number, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::State;

/// Idle cached connections are closed after this long without a query/execute.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const REAPER_INTERVAL: Duration = Duration::from_secs(5);

struct CachedConn {
    conn: Connection,
    last_used: Instant,
}

struct Inner {
    connections: HashMap<String, CachedConn>,
    idle_timeout: Duration,
}

/// Process-wide SQLite connection cache. Connections stay open for reuse
/// until `dbClose` or the idle timeout.
pub struct DbState {
    inner: Arc<Mutex<Inner>>,
}

impl DbState {
    pub fn new() -> Self {
        Self::spawn(DEFAULT_IDLE_TIMEOUT, true)
    }

    fn spawn(idle_timeout: Duration, start_reaper: bool) -> Self {
        let inner = Arc::new(Mutex::new(Inner {
            connections: HashMap::new(),
            idle_timeout,
        }));
        if start_reaper {
            let reaper = inner.clone();
            let _ = thread::Builder::new()
                .name("shell-db-reaper".into())
                .spawn(move || loop {
                    thread::sleep(REAPER_INTERVAL);
                    reap_idle(&reaper);
                });
        }
        DbState { inner }
    }
}

#[derive(Debug, Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Debug, Serialize)]
pub struct ExecuteResult {
    pub changes: u64,
    pub last_insert_rowid: i64,
}

enum SqlParam {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

impl ToSql for SqlParam {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        match self {
            SqlParam::Null => Ok(rusqlite::types::Null.into()),
            SqlParam::Integer(value) => Ok((*value).into()),
            SqlParam::Real(value) => Ok((*value).into()),
            SqlParam::Text(value) => Ok(value.as_str().into()),
        }
    }
}

/// A database name is a plain file name in the data root. Beyond the path
/// rules, the data root's reserved names are refused for every caller
/// (webview, CLI, MCP): dot-files and the files a hosted harness reads
/// there (`CLAUDE.md`, `AGENTS.md`, `.mcp.json`, ...) plus the `agent`
/// directory its work tree lives in. SQLite would otherwise create, or
/// occupy, them. No extension is required.
fn validate_db_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return Err("invalid database name".into());
    }
    crate::agent::security::validate_not_reserved(name)
        .map_err(|e| format!("invalid database name: {e}"))
}

/// The database file for `name`, which must stay inside the data root after
/// symlinks are resolved: a symlink planted in the data root (by a file
/// tool, an agent, another process) must not let SQLite open or create a
/// file elsewhere. A dangling symlink is refused too — SQLite would create
/// its target.
fn db_path(state: &ShellState, name: &str) -> Result<PathBuf, String> {
    validate_db_name(name)?;
    let path = state.data_root.join(name);
    if !path.starts_with(&state.data_root) {
        return Err("path escape".into());
    }
    let root = std::fs::canonicalize(&state.data_root)
        .map_err(|e| format!("resolve data directory: {e}"))?;
    match std::fs::symlink_metadata(&path) {
        // Not there yet: SQLite creates a plain file in the data root.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(root.join(name)),
        Err(e) => Err(format!("open database: {e}")),
        Ok(_) => {
            let resolved = std::fs::canonicalize(&path)
                .map_err(|_| "database path escapes the data directory".to_string())?;
            if resolved.starts_with(&root) && resolved != root {
                Ok(resolved)
            } else {
                Err("database path escapes the data directory".into())
            }
        }
    }
}

fn open_connection(state: &ShellState, name: &str) -> Result<Connection, String> {
    let path = db_path(state, name)?;
    let conn = Connection::open(path).map_err(|e| format!("open database: {e}"))?;
    confine_to_file(&conn)?;
    Ok(conn)
}

/// SQLite authorizer: refuse every `ATTACH` that could name a file.
/// `ATTACH` (and `VACUUM INTO`, which attaches its target) would read or
/// write any path the process can reach, escaping the data directory the
/// database name is confined to.
///
/// SQLite hands the authorizer the filename only when it is a string
/// literal; for a bound parameter (`ATTACH ?1`) or an expression
/// (`ATTACH ('a'||'b')`) `arg1` is NULL and the real name is only known at
/// run time — so NULL is refused too. What stays allowed is a non-null
/// empty name — a private temporary database, what a plain `VACUUM`
/// attaches internally (as the literal `''`) — and `:memory:`.
unsafe extern "C" fn deny_file_attach(
    _user_data: *mut std::os::raw::c_void,
    action: std::os::raw::c_int,
    arg1: *const std::os::raw::c_char,
    _arg2: *const std::os::raw::c_char,
    _arg3: *const std::os::raw::c_char,
    _arg4: *const std::os::raw::c_char,
) -> std::os::raw::c_int {
    use rusqlite::ffi;
    if action != ffi::SQLITE_ATTACH {
        return ffi::SQLITE_OK;
    }
    if arg1.is_null() {
        return ffi::SQLITE_DENY;
    }
    // SAFETY: SQLite passes a NUL-terminated string valid for this call.
    let target = unsafe { std::ffi::CStr::from_ptr(arg1) }.to_bytes();
    if target.is_empty() || target == b":memory:" {
        ffi::SQLITE_OK
    } else {
        ffi::SQLITE_DENY
    }
}

/// Most databases a connection may have attached besides `main` and
/// `temp`. A plain `VACUUM` attaches one transient database (its temporary
/// copy) and counts against this limit, so it must stay at least 1; with 1
/// the only other use is a single `:memory:` attach (while that is attached,
/// `VACUUM` fails with "too many attached databases" until it is detached).
/// A second layer behind the authorizer: even a filename it let through
/// could not be attached alongside another.
const MAX_ATTACHED: std::os::raw::c_int = 1;

/// Keep a connection to its one database file: install the authorizer
/// above and cap attached databases. Applied to every connection (webview
/// `dbQuery`/`dbExecute`, the MCP `db_*` tools, the CLI), none of which has
/// a use for `ATTACH`. Raw FFI because rusqlite's safe `authorizer` and
/// `limit` need its `hooks` / `limits` features, which this build does not
/// enable.
fn confine_to_file(conn: &Connection) -> Result<(), String> {
    use rusqlite::ffi;
    // SAFETY: the handle is live for `conn`'s lifetime, the callback is a
    // plain function with no user data, and SQLite drops it on close.
    let rc = unsafe {
        ffi::sqlite3_set_authorizer(conn.handle(), Some(deny_file_attach), std::ptr::null_mut())
    };
    if rc != ffi::SQLITE_OK {
        return Err(format!("install database authorizer: error {rc}"));
    }
    // SAFETY: as above; `sqlite3_limit` only reads/writes the handle's limits.
    unsafe {
        ffi::sqlite3_limit(conn.handle(), ffi::SQLITE_LIMIT_ATTACHED, MAX_ATTACHED);
    }
    Ok(())
}

fn lock_inner(db: &DbState) -> Result<std::sync::MutexGuard<'_, Inner>, String> {
    db.inner
        .lock()
        .map_err(|_| "database state lock poisoned".to_string())
}

fn close_connection(conn: Connection) {
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    let _ = conn.close();
}

fn with_connection<T>(
    db: &DbState,
    shell: &ShellState,
    name: &str,
    f: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    let mut inner = lock_inner(db)?;
    if !inner.connections.contains_key(name) {
        let conn = open_connection(shell, name)?;
        inner.connections.insert(
            name.to_string(),
            CachedConn {
                conn,
                last_used: Instant::now(),
            },
        );
    }
    let cached = inner
        .connections
        .get_mut(name)
        .ok_or_else(|| "database connection missing".to_string())?;
    cached.last_used = Instant::now();
    f(&cached.conn)
}

fn close_cached(db: &DbState, db_name: Option<&str>) -> Result<(), String> {
    let mut inner = lock_inner(db)?;
    match db_name {
        Some(name) => {
            validate_db_name(name)?;
            if let Some(cached) = inner.connections.remove(name) {
                close_connection(cached.conn);
            }
        }
        None => {
            let leftover = std::mem::take(&mut inner.connections);
            for (_, cached) in leftover {
                close_connection(cached.conn);
            }
        }
    }
    Ok(())
}

fn reap_idle(inner: &Mutex<Inner>) {
    let Ok(mut guard) = inner.lock() else {
        return;
    };
    let timeout = guard.idle_timeout;
    let now = Instant::now();
    let stale: Vec<String> = guard
        .connections
        .iter()
        .filter(|(_, cached)| now.duration_since(cached.last_used) >= timeout)
        .map(|(name, _)| name.clone())
        .collect();
    for name in stale {
        if let Some(cached) = guard.connections.remove(&name) {
            close_connection(cached.conn);
        }
    }
}

fn sql_params(params: &[Value]) -> Result<Vec<SqlParam>, String> {
    params
        .iter()
        .map(|param| match param {
            Value::Null => Ok(SqlParam::Null),
            Value::Bool(value) => Ok(SqlParam::Integer(if *value { 1 } else { 0 })),
            Value::Number(number) => {
                if let Some(integer) = number.as_i64() {
                    Ok(SqlParam::Integer(integer))
                } else if let Some(float) = number.as_f64() {
                    Ok(SqlParam::Real(float))
                } else {
                    Err("invalid number parameter".into())
                }
            }
            Value::String(text) => Ok(SqlParam::Text(text.clone())),
            Value::Array(_) | Value::Object(_) => Err("unsupported parameter type".into()),
        })
        .collect()
}

fn value_from_row(row: &Row<'_>, index: usize) -> Result<Value, String> {
    match row
        .get_ref(index)
        .map_err(|e| format!("read column: {e}"))?
    {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(value) => Ok(Value::Number(value.into())),
        ValueRef::Real(value) => Ok(Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)),
        ValueRef::Text(value) => Ok(Value::String(String::from_utf8_lossy(value).into_owned())),
        ValueRef::Blob(_) => Ok(Value::Null),
    }
}

pub fn db_query(
    shell: &ShellState,
    db: &DbState,
    db_name: String,
    query: String,
    params: Option<Vec<Value>>,
) -> Result<QueryResult, String> {
    let sql_params = sql_params(&params.unwrap_or_default())?;
    with_connection(db, shell, &db_name, |connection| {
        let mut statement = connection
            .prepare(&query)
            .map_err(|e| format!("prepare query: {e}"))?;

        let column_count = statement.column_count();
        let columns = (0..column_count)
            .map(|index| statement.column_name(index).map(|name| name.to_string()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read columns: {e}"))?;

        let param_refs: Vec<&dyn ToSql> =
            sql_params.iter().map(|param| param as &dyn ToSql).collect();

        let mut rows = Vec::new();
        let mut row_iterator = statement
            .query(param_refs.as_slice())
            .map_err(|e| format!("execute query: {e}"))?;

        while let Some(row) = row_iterator.next().map_err(|e| format!("read row: {e}"))? {
            let mut values = Vec::with_capacity(column_count);
            for index in 0..column_count {
                values.push(value_from_row(row, index)?);
            }
            rows.push(values);
        }

        Ok(QueryResult { columns, rows })
    })
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_db_query(
    state: State<'_, ShellState>,
    db: State<'_, DbState>,
    db_name: String,
    query: String,
    params: Option<Vec<Value>>,
) -> Result<QueryResult, String> {
    db_query(&state, &db, db_name, query, params)
}

pub fn db_execute(
    shell: &ShellState,
    db: &DbState,
    db_name: String,
    query: String,
    params: Option<Vec<Value>>,
) -> Result<ExecuteResult, String> {
    let sql_params = sql_params(&params.unwrap_or_default())?;
    with_connection(db, shell, &db_name, |connection| {
        let mut statement = connection
            .prepare(&query)
            .map_err(|e| format!("prepare query: {e}"))?;

        let param_refs: Vec<&dyn ToSql> =
            sql_params.iter().map(|param| param as &dyn ToSql).collect();

        statement
            .execute(param_refs.as_slice())
            .map_err(|e| format!("execute query: {e}"))?;

        Ok(ExecuteResult {
            changes: connection.changes(),
            last_insert_rowid: connection.last_insert_rowid(),
        })
    })
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_db_execute(
    state: State<'_, ShellState>,
    db: State<'_, DbState>,
    db_name: String,
    query: String,
    params: Option<Vec<Value>>,
) -> Result<ExecuteResult, String> {
    db_execute(&state, &db, db_name, query, params)
}

pub fn db_close(db: &DbState, db_name: Option<&str>) -> Result<(), String> {
    close_cached(db, db_name)
}

#[tauri::command(rename_all = "camelCase")]
pub fn shell_db_close(db: State<'_, DbState>, db_name: Option<String>) -> Result<(), String> {
    db_close(&db, db_name.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::ShellState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// A fresh directory per call. The counter matters: macOS clocks tick
    /// in microseconds, so parallel tests could otherwise share (and
    /// delete) one another's directory.
    fn temp_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "app-ly-db-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup_with_timeout(idle: Duration) -> (PathBuf, ShellState, DbState) {
        let dir = temp_dir();
        let shell = ShellState {
            data_root: dir.clone(),
        };
        let db = DbState::spawn(idle, false);
        (dir, shell, db)
    }

    fn cached_count(db: &DbState) -> usize {
        db.inner.lock().map(|g| g.connections.len()).unwrap_or(0)
    }

    #[test]
    fn query_caches_connection_until_close() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        with_connection(&db, &shell, "app.db", |conn| {
            conn.execute_batch("CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1);")
                .map_err(|e| e.to_string())
        })
        .unwrap();
        with_connection(&db, &shell, "app.db", |_| Ok(())).unwrap();
        assert_eq!(cached_count(&db), 1);

        close_cached(&db, Some("app.db")).unwrap();
        assert_eq!(cached_count(&db), 0);
        std::fs::remove_file(dir.join("app.db")).expect("close must free the db file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_without_name_closes_all() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        with_connection(&db, &shell, "a.db", |_| Ok(())).unwrap();
        with_connection(&db, &shell, "b.db", |_| Ok(())).unwrap();
        assert_eq!(cached_count(&db), 2);

        close_cached(&db, None).unwrap();
        assert_eq!(cached_count(&db), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_unknown_name_is_ok() {
        let (dir, _shell, db) = setup_with_timeout(Duration::from_secs(30));
        close_cached(&db, Some("missing.db")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_timeout_closes_connection() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_millis(20));
        with_connection(&db, &shell, "app.db", |_| Ok(())).unwrap();
        assert_eq!(cached_count(&db), 1);

        std::thread::sleep(Duration::from_millis(30));
        reap_idle(&db.inner);
        assert_eq!(cached_count(&db), 0);
        std::fs::remove_file(dir.join("app.db")).expect("idle close must free the db file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attach_and_vacuum_into_cannot_leave_the_data_root() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        let outside = temp_dir();
        let target = outside.join("escaped.db");
        let target_sql = target.to_string_lossy().replace('\'', "''");

        db_execute(
            &shell,
            &db,
            "app.db".into(),
            "CREATE TABLE t (id INTEGER)".into(),
            None,
        )
        .unwrap();

        // ATTACH of any file is refused, through either entry point...
        let attach = format!("ATTACH DATABASE '{target_sql}' AS x");
        let error = db_execute(&shell, &db, "app.db".into(), attach.clone(), None).unwrap_err();
        assert!(error.contains("auth"), "{error}");
        assert!(db_query(&shell, &db, "app.db".into(), attach, None).is_err());
        let uri = format!("ATTACH DATABASE 'file:{target_sql}?mode=rwc' AS x");
        assert!(db_execute(&shell, &db, "app.db".into(), uri, None).is_err());

        // ...and so is VACUUM INTO, which attaches its target.
        let vacuum_into = format!("VACUUM INTO '{target_sql}'");
        let error = db_execute(&shell, &db, "app.db".into(), vacuum_into, None).unwrap_err();
        assert!(error.contains("auth"), "{error}");
        assert!(
            !target.exists(),
            "nothing may be written outside the data root"
        );

        // A plain VACUUM and an in-memory attach still work.
        db_execute(&shell, &db, "app.db".into(), "VACUUM".into(), None).unwrap();
        db_execute(
            &shell,
            &db,
            "app.db".into(),
            "ATTACH ':memory:' AS mem".into(),
            None,
        )
        .unwrap();

        close_cached(&db, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn attach_of_a_non_literal_filename_is_refused() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        let outside = temp_dir();
        let target = outside.join("escaped.db");
        let target_text = target.to_string_lossy().into_owned();

        // A bound parameter: the authorizer sees NULL, not the path.
        let error = db_execute(
            &shell,
            &db,
            "app.db".into(),
            "ATTACH ?1 AS x".into(),
            Some(vec![Value::String(target_text.clone())]),
        )
        .unwrap_err();
        assert!(error.contains("auth"), "{error}");
        assert!(db_query(
            &shell,
            &db,
            "app.db".into(),
            "ATTACH ?1 AS x".into(),
            Some(vec![Value::String(target_text.clone())]),
        )
        .is_err());

        // An expression, also NULL to the authorizer — even one that
        // evaluates to an allowed name.
        let (head, tail) = target_text.split_at(target_text.len() / 2);
        let expression = format!(
            "ATTACH ('{}' || '{}') AS x",
            head.replace('\'', "''"),
            tail.replace('\'', "''")
        );
        let error = db_execute(&shell, &db, "app.db".into(), expression, None).unwrap_err();
        assert!(error.contains("auth"), "{error}");
        let error = db_execute(
            &shell,
            &db,
            "app.db".into(),
            "ATTACH (':mem' || 'ory:') AS x".into(),
            None,
        )
        .unwrap_err();
        assert!(error.contains("auth"), "{error}");

        // VACUUM INTO a bound parameter is refused as well.
        let error = db_execute(
            &shell,
            &db,
            "app.db".into(),
            "VACUUM INTO ?1".into(),
            Some(vec![Value::String(target_text)]),
        )
        .unwrap_err();
        assert!(error.contains("auth"), "{error}");

        assert!(
            !target.exists(),
            "nothing may be written outside the data root"
        );

        close_cached(&db, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn reserved_and_dot_names_are_refused() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        for name in [
            "CLAUDE.md",
            "claude.md",
            "CLAUDE.local.md",
            "AGENTS.md",
            "agent",
            "Agent",
            ".mcp.json",
            ".env",
            ".hidden.db",
            "opencode.json",
            "agent.",
        ] {
            let error = db_execute(&shell, &db, name.into(), "CREATE TABLE t (x)".into(), None)
                .unwrap_err();
            assert!(error.contains("invalid database name"), "{name}: {error}");
            assert!(!dir.join(name).exists(), "{name} must not be created");
        }
        // Ordinary names, with or without an extension, still work.
        db_execute(
            &shell,
            &db,
            "notes".into(),
            "CREATE TABLE t (x)".into(),
            None,
        )
        .unwrap();
        db_execute(
            &shell,
            &db,
            "agent.db".into(),
            "CREATE TABLE t (x)".into(),
            None,
        )
        .unwrap();
        close_cached(&db, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_data_root_are_refused() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        let outside = temp_dir();
        // An existing database elsewhere, and a not-yet-existing target.
        let existing = outside.join("victim.db");
        rusqlite::Connection::open(&existing)
            .unwrap()
            .execute_batch("CREATE TABLE secret (x TEXT)")
            .unwrap();
        std::os::unix::fs::symlink(&existing, dir.join("link.db")).unwrap();
        std::os::unix::fs::symlink(outside.join("new.db"), dir.join("dangling.db")).unwrap();

        for name in ["link.db", "dangling.db"] {
            let error = db_query(
                &shell,
                &db,
                name.into(),
                "SELECT name FROM sqlite_master".into(),
                None,
            )
            .unwrap_err();
            assert!(error.contains("escapes"), "{name}: {error}");
        }
        assert!(!outside.join("new.db").exists());

        // A symlink that stays inside the data root is fine.
        db_execute(
            &shell,
            &db,
            "real.db".into(),
            "CREATE TABLE t (x)".into(),
            None,
        )
        .unwrap();
        std::os::unix::fs::symlink(dir.join("real.db"), dir.join("alias.db")).unwrap();
        db_query(
            &shell,
            &db,
            "alias.db".into(),
            "SELECT * FROM t".into(),
            None,
        )
        .unwrap();

        close_cached(&db, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn vacuum_works_under_the_attached_database_limit() {
        let (dir, shell, db) = setup_with_timeout(Duration::from_secs(30));
        db_execute(
            &shell,
            &db,
            "app.db".into(),
            "CREATE TABLE t (id INTEGER)".into(),
            None,
        )
        .unwrap();
        db_execute(
            &shell,
            &db,
            "app.db".into(),
            "INSERT INTO t VALUES (1), (2)".into(),
            None,
        )
        .unwrap();
        db_execute(
            &shell,
            &db,
            "app.db".into(),
            "DELETE FROM t WHERE id = 1".into(),
            None,
        )
        .unwrap();

        // Repeated plain VACUUMs: the transient attach is released each time.
        db_execute(&shell, &db, "app.db".into(), "VACUUM".into(), None).unwrap();
        db_execute(&shell, &db, "app.db".into(), "VACUUM".into(), None).unwrap();

        // One :memory: attach fits under the limit; a second does not.
        db_execute(
            &shell,
            &db,
            "app.db".into(),
            "ATTACH ':memory:' AS m1".into(),
            None,
        )
        .unwrap();
        let error = db_execute(
            &shell,
            &db,
            "app.db".into(),
            "ATTACH ':memory:' AS m2".into(),
            None,
        )
        .unwrap_err();
        assert!(error.contains("too many attached"), "{error}");
        db_execute(&shell, &db, "app.db".into(), "DETACH m1".into(), None).unwrap();
        db_execute(&shell, &db, "app.db".into(), "VACUUM".into(), None).unwrap();

        let rows = db_query(
            &shell,
            &db,
            "app.db".into(),
            "SELECT id FROM t".into(),
            None,
        )
        .unwrap();
        assert_eq!(rows.rows, vec![vec![Value::from(2)]]);

        close_cached(&db, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
