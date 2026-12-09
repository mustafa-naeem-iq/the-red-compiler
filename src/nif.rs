use core::ffi::{c_char, c_int, c_void};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::actor::ActorId;
use crate::sys::os;
use crate::value::{intern_symbol, DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE};

/// Determines whether a NIF executes inline (`Fast`) or on the Dirty-I/O pool (`DirtyIo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NifKind {
    Fast,
    DirtyIo,
}

/// Share-nothing host extension function signature (`DetachedValue` in/out only).
pub type NifFn =
    Arc<dyn Fn(&[DetachedValue]) -> Result<DetachedValue, String> + Send + Sync + 'static>;

#[derive(Clone, Debug)]
pub(crate) struct DirtyJob {
    pub nif_name: String,
    pub args: Vec<DetachedValue>,
    pub reply_to: ActorId,
    pub reply_tag: Option<DetachedValue>,
}

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;
const SQLITE_INTEGER: c_int = 1;
const SQLITE_FLOAT: c_int = 2;
const SQLITE_TEXT: c_int = 3;
const SQLITE_BLOB: c_int = 4;
const SQLITE_NULL: c_int = 5;

#[inline]
fn sqlite_transient() -> *mut c_void {
    (-1isize) as *mut c_void
}

struct SqliteApi {
    _handle: *mut c_void,
    libversion: unsafe extern "C" fn() -> *const c_char,
    open_v2: unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int,
    close_v2: unsafe extern "C" fn(*mut c_void) -> c_int,
    busy_timeout: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    exec: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *mut c_void,
        *mut c_void,
        *mut *mut c_char,
    ) -> c_int,
    prepare_v2: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *mut *const c_char,
    ) -> c_int,
    bind_null: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    bind_int64: unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int,
    bind_double: unsafe extern "C" fn(*mut c_void, c_int, f64) -> c_int,
    bind_text: unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, *mut c_void) -> c_int,
    step: unsafe extern "C" fn(*mut c_void) -> c_int,
    column_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    column_name: unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char,
    column_type: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    column_int64: unsafe extern "C" fn(*mut c_void, c_int) -> i64,
    column_double: unsafe extern "C" fn(*mut c_void, c_int) -> f64,
    column_text: unsafe extern "C" fn(*mut c_void, c_int) -> *const u8,
    column_bytes: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    finalize: unsafe extern "C" fn(*mut c_void) -> c_int,
    errmsg: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    free: unsafe extern "C" fn(*mut c_void),
}

unsafe impl Send for SqliteApi {}
unsafe impl Sync for SqliteApi {}

static SQLITE_API: OnceLock<Result<SqliteApi, String>> = OnceLock::new();

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &str) -> Result<T, String> {
    let cname = CString::new(name).map_err(|e| e.to_string())?;
    let sym = os::dlsym(handle, cname.as_ptr());
    if sym.is_null() {
        return Err(format!("libsqlite3 symbol '{name}' not found"));
    }
    Ok(core::mem::transmute_copy::<*mut c_void, T>(&sym))
}

fn sqlite_api() -> Result<&'static SqliteApi, String> {
    let res = SQLITE_API.get_or_init(|| unsafe {
        #[cfg(target_os = "macos")]
        let candidates = ["/usr/lib/libsqlite3.dylib"];
        #[cfg(target_os = "linux")]
        let candidates = ["libsqlite3.so.0", "libsqlite3.so"];

        let mut handle = core::ptr::null_mut();
        for cand in candidates {
            let cpath = CString::new(cand).unwrap();
            let h = os::dlopen(cpath.as_ptr(), os::RTLD_LAZY);
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err("failed to dlopen system libsqlite3".to_string());
        }

        Ok(SqliteApi {
            _handle: handle,
            libversion: load_sym(handle, "sqlite3_libversion")?,
            open_v2: load_sym(handle, "sqlite3_open_v2")?,
            close_v2: load_sym(handle, "sqlite3_close_v2")?,
            busy_timeout: load_sym(handle, "sqlite3_busy_timeout")?,
            exec: load_sym(handle, "sqlite3_exec")?,
            prepare_v2: load_sym(handle, "sqlite3_prepare_v2")?,
            bind_null: load_sym(handle, "sqlite3_bind_null")?,
            bind_int64: load_sym(handle, "sqlite3_bind_int64")?,
            bind_double: load_sym(handle, "sqlite3_bind_double")?,
            bind_text: load_sym(handle, "sqlite3_bind_text")?,
            step: load_sym(handle, "sqlite3_step")?,
            column_count: load_sym(handle, "sqlite3_column_count")?,
            column_name: load_sym(handle, "sqlite3_column_name")?,
            column_type: load_sym(handle, "sqlite3_column_type")?,
            column_int64: load_sym(handle, "sqlite3_column_int64")?,
            column_double: load_sym(handle, "sqlite3_column_double")?,
            column_text: load_sym(handle, "sqlite3_column_text")?,
            column_bytes: load_sym(handle, "sqlite3_column_bytes")?,
            finalize: load_sym(handle, "sqlite3_finalize")?,
            errmsg: load_sym(handle, "sqlite3_errmsg")?,
            free: load_sym(handle, "sqlite3_free")?,
        })
    });
    match res {
        Ok(api) => Ok(api),
        Err(e) => Err(e.clone()),
    }
}

struct SqliteConn {
    raw: *mut c_void,
    api: &'static SqliteApi,
}

unsafe impl Send for SqliteConn {}

impl Drop for SqliteConn {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                let _ = (self.api.close_v2)(self.raw);
            }
            self.raw = core::ptr::null_mut();
        }
    }
}

struct StmtGuard {
    stmt: *mut c_void,
    api: &'static SqliteApi,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe {
                let _ = (self.api.finalize)(self.stmt);
            }
            self.stmt = core::ptr::null_mut();
        }
    }
}

struct SqliteStore {
    next_id: AtomicU64,
    conns: Mutex<HashMap<u64, Arc<Mutex<SqliteConn>>>>,
}

impl SqliteStore {
    fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, id: u64) -> Result<Arc<Mutex<SqliteConn>>, String> {
        self.conns
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("sqlite handle {id} not found or closed"))
    }
}

fn detached_to_str(val: &DetachedValue, label: &str) -> Result<String, String> {
    match val {
        DetachedValue::Str(s) => Ok(s.clone()),
        DetachedValue::FrozenBin(b) => core::str::from_utf8(b)
            .map(|s| s.to_string())
            .map_err(|_| format!("{label}: expected valid UTF-8 string")),
        _ => Err(format!("{label}: expected string")),
    }
}

fn detached_to_id(val: &DetachedValue, label: &str) -> Result<u64, String> {
    match val {
        DetachedValue::Imm(raw) => match RedValue(*raw).as_int() {
            Some(n) if n > 0 => Ok(n as u64),
            _ => Err(format!("{label}: expected positive integer handle")),
        },
        _ => Err(format!("{label}: expected positive integer handle")),
    }
}

fn sqlite_errmsg(api: &SqliteApi, db: *mut c_void) -> String {
    unsafe {
        let p = (api.errmsg)(db);
        if p.is_null() {
            "sqlite error".to_string()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

fn nif_sqlite_version(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("sqlite_version takes 0 arguments".to_string());
    }
    let api = sqlite_api()?;
    let ver = unsafe {
        let ptr = (api.libversion)();
        if ptr.is_null() {
            "unknown".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };
    Ok(DetachedValue::Str(ver))
}

fn nif_sqlite_open(store: &SqliteStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("sqlite_open expects (path)".to_string());
    }
    let api = sqlite_api()?;
    let path = detached_to_str(&args[0], "sqlite_open path")?;
    let cpath = CString::new(path.as_str()).map_err(|e| e.to_string())?;
    let mut raw_db: *mut c_void = core::ptr::null_mut();
    let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX;
    let rc = unsafe { (api.open_v2)(cpath.as_ptr(), &mut raw_db, flags, core::ptr::null()) };
    if rc != SQLITE_OK || raw_db.is_null() {
        let msg = if raw_db.is_null() {
            format!("sqlite3_open_v2 failed with code {rc}")
        } else {
            let m = sqlite_errmsg(api, raw_db);
            let _ = unsafe { (api.close_v2)(raw_db) };
            m
        };
        return Err(msg);
    }

    unsafe {
        let _ = (api.busy_timeout)(raw_db, 5000);
        if path != ":memory:" && !path.starts_with("file::memory:") {
            let pragma = CString::new("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
                .expect("static sql");
            let mut errmsg: *mut c_char = core::ptr::null_mut();
            let prc = (api.exec)(
                raw_db,
                pragma.as_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                &mut errmsg,
            );
            if !errmsg.is_null() {
                (api.free)(errmsg as *mut c_void);
            }
            if prc != SQLITE_OK {
                let _ = prc;
            }
        }
    }

    let id = store.next_id.fetch_add(1, Ordering::Relaxed);
    store
        .conns
        .lock()
        .unwrap()
        .insert(id, Arc::new(Mutex::new(SqliteConn { raw: raw_db, api })));
    Ok(DetachedValue::Imm(RedValue::from_int(id as i64).0))
}

fn nif_sqlite_exec(store: &SqliteStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 2 {
        return Err("sqlite_exec expects (db_id, sql)".to_string());
    }
    let id = detached_to_id(&args[0], "sqlite_exec db_id")?;
    let sql = detached_to_str(&args[1], "sqlite_exec sql")?;
    let csql = CString::new(sql).map_err(|e| e.to_string())?;
    let conn_arc = store.get(id)?;
    let conn = conn_arc.lock().unwrap();

    let mut errmsg: *mut c_char = core::ptr::null_mut();
    let rc = unsafe {
        (conn.api.exec)(
            conn.raw,
            csql.as_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &mut errmsg,
        )
    };
    if rc != SQLITE_OK {
        let msg = if !errmsg.is_null() {
            let s = unsafe { CStr::from_ptr(errmsg).to_string_lossy().into_owned() };
            unsafe { (conn.api.free)(errmsg as *mut c_void) };
            s
        } else {
            sqlite_errmsg(conn.api, conn.raw)
        };
        return Err(msg);
    }
    let ok_sym = intern_symbol("ok");
    Ok(DetachedValue::Imm(RedValue::from_symbol(ok_sym).0))
}

fn nif_sqlite_query(store: &SqliteStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() < 2 {
        return Err("sqlite_query expects (db_id, sql, ...params)".to_string());
    }
    let id = detached_to_id(&args[0], "sqlite_query db_id")?;
    let sql = detached_to_str(&args[1], "sqlite_query sql")?;
    let conn_arc = store.get(id)?;
    let conn = conn_arc.lock().unwrap();
    let api = conn.api;

    let mut raw_stmt: *mut c_void = core::ptr::null_mut();
    let rc = unsafe {
        (api.prepare_v2)(
            conn.raw,
            sql.as_ptr() as *const c_char,
            sql.len() as c_int,
            &mut raw_stmt,
            core::ptr::null_mut(),
        )
    };
    if rc != SQLITE_OK || raw_stmt.is_null() {
        return Err(sqlite_errmsg(api, conn.raw));
    }
    let _guard = StmtGuard {
        stmt: raw_stmt,
        api,
    };

    for (idx, param) in args[2..].iter().enumerate() {
        let bind_idx = (idx + 1) as c_int;
        let brc = match param {
            DetachedValue::Imm(raw) => {
                let rv = RedValue(*raw);
                if rv.is_nil() {
                    unsafe { (api.bind_null)(raw_stmt, bind_idx) }
                } else if rv.0 == RED_FALSE {
                    unsafe { (api.bind_int64)(raw_stmt, bind_idx, 0) }
                } else if rv.0 == RED_TRUE {
                    unsafe { (api.bind_int64)(raw_stmt, bind_idx, 1) }
                } else if let Some(n) = rv.as_int() {
                    unsafe { (api.bind_int64)(raw_stmt, bind_idx, n) }
                } else {
                    unsafe { (api.bind_int64)(raw_stmt, bind_idx, *raw) }
                }
            }
            DetachedValue::Float(f) => unsafe { (api.bind_double)(raw_stmt, bind_idx, *f) },
            DetachedValue::Str(s) => {
                let ptr = if s.is_empty() {
                    b"".as_ptr() as *const c_char
                } else {
                    s.as_ptr() as *const c_char
                };
                unsafe {
                    (api.bind_text)(
                        raw_stmt,
                        bind_idx,
                        ptr,
                        s.len() as c_int,
                        sqlite_transient(),
                    )
                }
            }
            DetachedValue::FrozenBin(b) => {
                let ptr = if b.is_empty() {
                    b"".as_ptr() as *const c_char
                } else {
                    b.as_ptr() as *const c_char
                };
                unsafe {
                    (api.bind_text)(
                        raw_stmt,
                        bind_idx,
                        ptr,
                        b.len() as c_int,
                        sqlite_transient(),
                    )
                }
            }
            other => {
                let txt = other.display_string();
                unsafe {
                    (api.bind_text)(
                        raw_stmt,
                        bind_idx,
                        txt.as_ptr() as *const c_char,
                        txt.len() as c_int,
                        sqlite_transient(),
                    )
                }
            }
        };
        if brc != SQLITE_OK {
            return Err(sqlite_errmsg(api, conn.raw));
        }
    }

    let col_count = unsafe { (api.column_count)(raw_stmt) } as usize;
    let mut col_names = Vec::with_capacity(col_count);
    for col in 0..col_count {
        let name = unsafe {
            let p = (api.column_name)(raw_stmt, col as c_int);
            if p.is_null() {
                format!("col_{col}")
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        col_names.push(name);
    }

    let mut rows = Vec::new();
    loop {
        let src = unsafe { (api.step)(raw_stmt) };
        if src == SQLITE_DONE {
            break;
        }
        if src != SQLITE_ROW {
            return Err(sqlite_errmsg(api, conn.raw));
        }
        let mut row_entries = Vec::with_capacity(col_count);
        for (col, cname) in col_names.iter().enumerate() {
            let ci = col as c_int;
            let ctype = unsafe { (api.column_type)(raw_stmt, ci) };
            let cell = match ctype {
                SQLITE_NULL => DetachedValue::Imm(RED_NIL),
                SQLITE_INTEGER => {
                    let n = unsafe { (api.column_int64)(raw_stmt, ci) };
                    DetachedValue::Imm(RedValue::from_int(n).0)
                }
                SQLITE_FLOAT => {
                    let f = unsafe { (api.column_double)(raw_stmt, ci) };
                    DetachedValue::Float(f)
                }
                SQLITE_TEXT | SQLITE_BLOB => unsafe {
                    let ptr = (api.column_text)(raw_stmt, ci);
                    let len = (api.column_bytes)(raw_stmt, ci).max(0) as usize;
                    if ptr.is_null() || len == 0 {
                        DetachedValue::Str(String::new())
                    } else {
                        let slice = core::slice::from_raw_parts(ptr, len);
                        DetachedValue::Str(String::from_utf8_lossy(slice).into_owned())
                    }
                },
                _ => DetachedValue::Imm(RED_NIL),
            };
            row_entries.push((DetachedValue::Str(cname.clone()), cell));
        }
        rows.push(DetachedValue::Map(row_entries));
    }

    Ok(DetachedValue::Array(rows))
}

fn nif_sqlite_close(store: &SqliteStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("sqlite_close expects (db_id)".to_string());
    }
    let id = detached_to_id(&args[0], "sqlite_close db_id")?;
    let removed = store.conns.lock().unwrap().remove(&id).is_some();
    Ok(DetachedValue::Imm(if removed {
        RED_TRUE
    } else {
        RED_FALSE
    }))
}

pub(crate) struct NifRegistry {
    entries: Mutex<HashMap<String, (NifKind, NifFn)>>,
    _sqlite_store: Arc<SqliteStore>,
}

impl NifRegistry {
    pub fn new_with_builtins() -> Self {
        let store = Arc::new(SqliteStore::new());
        let reg = Self {
            entries: Mutex::new(HashMap::new()),
            _sqlite_store: Arc::clone(&store),
        };

        reg.register(
            "sqlite_version",
            NifKind::Fast,
            Arc::new(|args| nif_sqlite_version(args)),
        );

        let s_open = Arc::clone(&store);
        reg.register(
            "sqlite_open",
            NifKind::DirtyIo,
            Arc::new(move |args| nif_sqlite_open(&s_open, args)),
        );

        let s_exec = Arc::clone(&store);
        reg.register(
            "sqlite_exec",
            NifKind::DirtyIo,
            Arc::new(move |args| nif_sqlite_exec(&s_exec, args)),
        );

        let s_query = Arc::clone(&store);
        reg.register(
            "sqlite_query",
            NifKind::DirtyIo,
            Arc::new(move |args| nif_sqlite_query(&s_query, args)),
        );

        let s_close = Arc::clone(&store);
        reg.register(
            "sqlite_close",
            NifKind::Fast,
            Arc::new(move |args| nif_sqlite_close(&s_close, args)),
        );

        reg
    }

    pub fn register(&self, name: &str, kind: NifKind, func: NifFn) {
        self.entries
            .lock()
            .unwrap()
            .insert(name.to_string(), (kind, func));
    }

    pub fn lookup(&self, name: &str) -> Option<(NifKind, NifFn)> {
        self.entries
            .lock()
            .unwrap()
            .get(name)
            .map(|(k, f)| (*k, Arc::clone(f)))
    }

    pub fn call_sync(&self, name: &str, args: &[DetachedValue]) -> Result<DetachedValue, String> {
        let Some((_, func)) = self.lookup(name) else {
            return Err(format!("unknown NIF '{name}'"));
        };
        func(args)
    }
}
