use core::ffi::{c_char, c_int, c_void};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::actor::ActorId;
use crate::sys::os;
use crate::value::{
    intern_symbol, symbol_name, ActorHeap, DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE,
};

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
pub(crate) enum DirtyJobKind {
    Nif {
        nif_name: String,
        args: Vec<DetachedValue>,
    },
    Port {
        pool: String,
        op: String,
        payload: DetachedValue,
        timeout_ms: u64,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct DirtyJob {
    pub kind: DirtyJobKind,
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

const MAX_JSON_DEPTH: usize = 64;

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<DetachedValue, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("json max nesting depth exceeded".to_string());
        }
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("unexpected end of json".to_string());
        };
        match b {
            b'n' => self.expect_lit(b"null", DetachedValue::Imm(RED_NIL)),
            b't' => self.expect_lit(b"true", DetachedValue::Imm(RED_TRUE)),
            b'f' => self.expect_lit(b"false", DetachedValue::Imm(RED_FALSE)),
            b'"' => self.parse_string().map(DetachedValue::Str),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("unexpected json byte '{}'", other as char)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: DetachedValue) -> Result<DetachedValue, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("invalid json literal".to_string())
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape in json".to_string());
        }
        let s = core::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid \\u escape".to_string())?;
        self.pos += 4;
        u32::from_str_radix(s, 16).map_err(|_| format!("invalid hex in \\u{s}"))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err("unterminated escape in json string".to_string());
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
                        out.push(ch);
                    }
                    other => return Err(format!("invalid json escape \\{}", other as char)),
                }
            } else {
                let s = core::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| "invalid utf8 in json".to_string())?;
                let ch = s.chars().next().unwrap();
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated json string".to_string())
    }

    fn parse_number(&mut self) -> Result<DetachedValue, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        let slice = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid json number".to_string())?;
        if is_float {
            let f: f64 = slice
                .parse()
                .map_err(|_| format!("invalid json float '{slice}'"))?;
            Ok(DetachedValue::Float(f))
        } else if let Ok(n) = slice.parse::<i64>() {
            if (-(1i64 << 62)..=(1i64 << 62) - 1).contains(&n) {
                Ok(DetachedValue::Imm(RedValue::from_int(n).0))
            } else {
                Ok(DetachedValue::Float(n as f64))
            }
        } else {
            let f: f64 = slice
                .parse()
                .map_err(|_| format!("invalid json number '{slice}'"))?;
            Ok(DetachedValue::Float(f))
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<DetachedValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(DetachedValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(DetachedValue::Array(items));
                }
                _ => return Err("expected ',' or ']' in json array".to_string()),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<DetachedValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(DetachedValue::Map(entries));
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err("expected string key in json object".to_string());
            }
            let k = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("expected ':' after json object key".to_string());
            }
            self.pos += 1;
            let v = self.parse_value(depth)?;
            entries.push((DetachedValue::Str(k), v));
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(DetachedValue::Map(entries));
                }
                _ => return Err("expected ',' or '}' in json object".to_string()),
            }
        }
    }
}

fn json_escape_into(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use core::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_write_val(val: &DetachedValue, out: &mut String, depth: usize) -> Result<(), String> {
    if depth > MAX_JSON_DEPTH {
        return Err("json_generate max nesting depth exceeded".to_string());
    }
    match val {
        DetachedValue::Imm(raw) => {
            let rv = RedValue(*raw);
            if rv.is_nil() {
                out.push_str("null");
            } else if rv.0 == RED_TRUE {
                out.push_str("true");
            } else if rv.0 == RED_FALSE {
                out.push_str("false");
            } else if let Some(n) = rv.as_int() {
                out.push_str(&n.to_string());
            } else if let Some(sid) = rv.as_symbol() {
                let sname = symbol_name(sid).unwrap_or_else(|| format!("sym#{sid}"));
                json_escape_into(&sname, out);
            } else if let Some(pid) = rv.as_pid() {
                out.push_str(&format!("\"#<Actor:{pid}>\""));
            } else {
                out.push_str("null");
            }
        }
        DetachedValue::Float(f) => {
            if f.is_finite() {
                if f.fract() == 0.0 {
                    out.push_str(&format!("{f:.1}"));
                } else {
                    out.push_str(&f.to_string());
                }
            } else {
                out.push_str("null");
            }
        }
        DetachedValue::Str(s) => json_escape_into(s, out),
        DetachedValue::FrozenBin(b) => {
            json_escape_into(&String::from_utf8_lossy(b), out);
        }
        DetachedValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_write_val(item, out, depth + 1)?;
            }
            out.push(']');
        }
        DetachedValue::Map(entries)
        | DetachedValue::MapWithDefault { entries, .. } => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let k_str = k.display_string();
                json_escape_into(&k_str, out);
                out.push(':');
                json_write_val(v, out, depth + 1)?;
            }
            out.push('}');
        }
        DetachedValue::Object { class_id, fields } => {
            out.push('{');
            let cname = symbol_name(*class_id).unwrap_or_else(|| format!("Class#{class_id}"));
            json_escape_into("__class__", out);
            out.push(':');
            json_escape_into(&cname, out);
            for (fid, fv) in fields {
                out.push(',');
                let raw_name = symbol_name(*fid).unwrap_or_else(|| format!("field#{fid}"));
                let trimmed = raw_name.strip_prefix('@').unwrap_or(&raw_name);
                json_escape_into(trimmed, out);
                out.push(':');
                json_write_val(fv, out, depth + 1)?;
            }
            out.push('}');
        }
        DetachedValue::Closure { slot_id, .. } => {
            json_escape_into(&format!("#<Proc:slot#{slot_id}>"), out);
        }
        DetachedValue::Range {
            start,
            end,
            exclusive,
        } => {
            let s = if *exclusive {
                format!("{start}...{end}")
            } else {
                format!("{start}..{end}")
            };
            json_escape_into(&s, out);
        }
        DetachedValue::Regex { pattern, flags } => {
            let f = crate::regex_engine::flags_to_string(*flags);
            json_escape_into(&format!("/{pattern}/{f}"), out);
        }
    }
    Ok(())
}

pub(crate) fn json_parse_str(src: &str) -> Result<DetachedValue, String> {
    let mut p = JsonParser::new(src);
    let val = p.parse_value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err("trailing characters after json value".to_string());
    }
    Ok(val)
}

pub(crate) fn json_generate_val(val: &DetachedValue) -> Result<String, String> {
    let mut out = String::new();
    json_write_val(val, &mut out, 0)?;
    Ok(out)
}

fn nif_json_parse(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("json_parse expects (str)".to_string());
    }
    let src = detached_to_str(&args[0], "json_parse")?;
    json_parse_str(&src)
}

fn nif_json_generate(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("json_generate expects (value)".to_string());
    }
    let out = json_generate_val(&args[0])?;
    Ok(DetachedValue::Str(out))
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = core::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_chunked_body(rest: &[u8], max_body: usize) -> Result<Option<(usize, Vec<u8>)>, String> {
    let mut pos = 0usize;
    let mut decoded = Vec::new();
    loop {
        let Some(crlf_rel) = rest[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = core::str::from_utf8(&rest[pos..pos + crlf_rel])
            .map_err(|_| "invalid chunked size header".to_string())?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid hex chunk size '{hex_part}'"))?;
        pos += crlf_rel + 2;

        if chunk_len == 0 {
            if pos + 2 <= rest.len() && &rest[pos..pos + 2] == b"\r\n" {
                return Ok(Some((pos + 2, decoded)));
            }
            if let Some(tr_rel) = rest[pos..].windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(Some((pos + tr_rel + 4, decoded)));
            }
            return Ok(None);
        }

        if decoded.len().saturating_add(chunk_len) > max_body {
            return Err("chunked HTTP body exceeds 16 MiB limit".to_string());
        }
        if pos + chunk_len + 2 > rest.len() {
            return Ok(None);
        }
        if &rest[pos + chunk_len..pos + chunk_len + 2] != b"\r\n" {
            return Err("malformed CRLF after HTTP chunk".to_string());
        }
        decoded.extend_from_slice(&rest[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
}

struct ParsedHttp {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: String,
    keep_alive: bool,
    complete: bool,
    consumed: usize,
    incomplete_stream: bool,
}

fn parse_http_raw(raw: &[u8], stream_mode: bool) -> Result<ParsedHttp, String> {
    const MAX_HTTP_HDR: usize = 64 * 1024;
    const MAX_HTTP_BODY: usize = 16 * 1024 * 1024;

    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        if raw.len() > MAX_HTTP_HDR {
            return Err("HTTP headers exceed 64 KiB limit".to_string());
        }
        return Ok(ParsedHttp {
            method: String::new(),
            path: String::new(),
            query: Vec::new(),
            headers: Vec::new(),
            body: String::new(),
            keep_alive: false,
            complete: false,
            consumed: 0,
            incomplete_stream: stream_mode,
        });
    };
    if hdr_end > MAX_HTTP_HDR {
        return Err("HTTP headers exceed 64 KiB limit".to_string());
    }

    let head = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut req_parts = req_line.split_whitespace();
    let method = req_parts.next().unwrap_or("GET").to_string();
    let target = req_parts.next().unwrap_or("/");
    let version = req_parts.next().unwrap_or("HTTP/1.1");

    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let mut query = Vec::new();
    if let Some(qs) = raw_query {
        for pair in qs.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            query.push((url_decode(k), url_decode(v)));
        }
    }

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    let mut is_chunked = false;
    let mut conn_hdr: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim().to_string();
            if kl == "content-length" {
                content_length = vt.parse::<usize>().unwrap_or(0);
            } else if kl == "transfer-encoding" && vt.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if kl == "connection" {
                conn_hdr = Some(vt.to_ascii_lowercase());
            }
            headers.push((kl, vt));
        }
    }
    if content_length > MAX_HTTP_BODY {
        return Err("HTTP Content-Length exceeds 16 MiB limit".to_string());
    }

    let rest = &raw[hdr_end + 4..];
    let (complete, consumed, body) = if is_chunked {
        match decode_chunked_body(rest, MAX_HTTP_BODY)? {
            Some((body_consumed, decoded)) => (
                true,
                hdr_end + 4 + body_consumed,
                String::from_utf8_lossy(&decoded).into_owned(),
            ),
            None => (false, 0, String::new()),
        }
    } else {
        let complete = rest.len() >= content_length;
        let consumed = if complete {
            hdr_end + 4 + content_length
        } else {
            0
        };
        let body_slice = &rest[..rest.len().min(content_length)];
        (
            complete,
            consumed,
            String::from_utf8_lossy(body_slice).into_owned(),
        )
    };

    if stream_mode && !complete {
        return Ok(ParsedHttp {
            method: String::new(),
            path: String::new(),
            query: Vec::new(),
            headers: Vec::new(),
            body: String::new(),
            keep_alive: false,
            complete: false,
            consumed: 0,
            incomplete_stream: true,
        });
    }

    let keep_alive = if version == "HTTP/1.0" {
        conn_hdr
            .as_deref()
            .is_some_and(|c| c.contains("keep-alive"))
    } else {
        !conn_hdr.as_deref().is_some_and(|c| c.contains("close"))
    };

    Ok(ParsedHttp {
        method,
        path: url_decode(raw_path),
        query,
        headers,
        body,
        keep_alive,
        complete,
        consumed,
        incomplete_stream: false,
    })
}

fn parse_http_bytes(raw: &[u8], stream_mode: bool) -> Result<DetachedValue, String> {
    let parsed = parse_http_raw(raw, stream_mode)?;
    if parsed.incomplete_stream {
        return Ok(DetachedValue::Map(vec![
            (
                DetachedValue::Str("complete".to_string()),
                DetachedValue::Imm(RED_FALSE),
            ),
            (
                DetachedValue::Str("consumed".to_string()),
                DetachedValue::Imm(RedValue::from_int(0).0),
            ),
            (
                DetachedValue::Str("remainder".to_string()),
                DetachedValue::Str(String::from_utf8_lossy(raw).into_owned()),
            ),
        ]));
    }
    if !stream_mode && !parsed.complete && parsed.method.is_empty() {
        return Ok(DetachedValue::Map(vec![(
            DetachedValue::Str("complete".to_string()),
            DetachedValue::Imm(RED_FALSE),
        )]));
    }

    let query_entries = parsed
        .query
        .into_iter()
        .map(|(k, v)| (DetachedValue::Str(k), DetachedValue::Str(v)))
        .collect();
    let header_entries = parsed
        .headers
        .into_iter()
        .map(|(k, v)| (DetachedValue::Str(k), DetachedValue::Str(v)))
        .collect();

    let mut map = vec![
        (
            DetachedValue::Str("method".into()),
            DetachedValue::Str(parsed.method),
        ),
        (
            DetachedValue::Str("path".into()),
            DetachedValue::Str(parsed.path),
        ),
        (
            DetachedValue::Str("query".into()),
            DetachedValue::Map(query_entries),
        ),
        (
            DetachedValue::Str("headers".into()),
            DetachedValue::Map(header_entries),
        ),
        (
            DetachedValue::Str("body".into()),
            DetachedValue::Str(parsed.body),
        ),
        (
            DetachedValue::Str("keep_alive".into()),
            DetachedValue::Imm(if parsed.keep_alive {
                RED_TRUE
            } else {
                RED_FALSE
            }),
        ),
        (
            DetachedValue::Str("complete".into()),
            DetachedValue::Imm(if parsed.complete { RED_TRUE } else { RED_FALSE }),
        ),
    ];

    if stream_mode {
        map.push((
            DetachedValue::Str("consumed".into()),
            DetachedValue::Imm(RedValue::from_int(parsed.consumed as i64).0),
        ));
        let rem = if parsed.consumed >= raw.len() {
            String::new()
        } else {
            String::from_utf8_lossy(&raw[parsed.consumed..]).into_owned()
        };
        map.push((DetachedValue::Str("remainder".into()), DetachedValue::Str(rem)));
    }

    Ok(DetachedValue::Map(map))
}

pub(crate) fn parse_http_bytes_into_heap(
    heap: &mut ActorHeap,
    raw: &[u8],
    stream_mode: bool,
) -> Result<RedValue, String> {
    let parsed = parse_http_raw(raw, stream_mode)?;
    let heap_err = |_| "actor heap out of memory".to_string();

    if parsed.incomplete_stream {
        let k_complete = heap.alloc_str("complete").map_err(heap_err)?;
        let k_consumed = heap.alloc_str("consumed").map_err(heap_err)?;
        let k_remainder = heap.alloc_str("remainder").map_err(heap_err)?;
        let v_rem = heap
            .alloc_str(String::from_utf8_lossy(raw).into_owned())
            .map_err(heap_err)?;
        return heap
            .alloc_map(vec![
                (k_complete, RedValue(RED_FALSE)),
                (k_consumed, RedValue::from_int(0)),
                (k_remainder, v_rem),
            ])
            .map_err(heap_err);
    }
    if !stream_mode && !parsed.complete && parsed.method.is_empty() {
        let k_complete = heap.alloc_str("complete").map_err(heap_err)?;
        return heap
            .alloc_map(vec![(k_complete, RedValue(RED_FALSE))])
            .map_err(heap_err);
    }

    let mut query_entries = Vec::with_capacity(parsed.query.len());
    for (k, v) in parsed.query {
        let hk = heap.alloc_str(k).map_err(heap_err)?;
        let hv = heap.alloc_str(v).map_err(heap_err)?;
        query_entries.push((hk, hv));
    }
    let query_map = heap.alloc_map(query_entries).map_err(heap_err)?;

    let mut header_entries = Vec::with_capacity(parsed.headers.len());
    for (k, v) in parsed.headers {
        let hk = heap.alloc_str(k).map_err(heap_err)?;
        let hv = heap.alloc_str(v).map_err(heap_err)?;
        header_entries.push((hk, hv));
    }
    let headers_map = heap.alloc_map(header_entries).map_err(heap_err)?;

    let k_method = heap.alloc_str("method").map_err(heap_err)?;
    let v_method = heap.alloc_str(parsed.method).map_err(heap_err)?;
    let k_path = heap.alloc_str("path").map_err(heap_err)?;
    let v_path = heap.alloc_str(parsed.path).map_err(heap_err)?;
    let k_query = heap.alloc_str("query").map_err(heap_err)?;
    let k_headers = heap.alloc_str("headers").map_err(heap_err)?;
    let k_body = heap.alloc_str("body").map_err(heap_err)?;
    let v_body = heap.alloc_str(parsed.body).map_err(heap_err)?;
    let k_ka = heap.alloc_str("keep_alive").map_err(heap_err)?;
    let v_ka = RedValue(if parsed.keep_alive {
        RED_TRUE
    } else {
        RED_FALSE
    });
    let k_complete = heap.alloc_str("complete").map_err(heap_err)?;
    let v_complete = RedValue(if parsed.complete { RED_TRUE } else { RED_FALSE });

    let mut map = Vec::with_capacity(if stream_mode { 9 } else { 7 });
    map.push((k_method, v_method));
    map.push((k_path, v_path));
    map.push((k_query, query_map));
    map.push((k_headers, headers_map));
    map.push((k_body, v_body));
    map.push((k_ka, v_ka));
    map.push((k_complete, v_complete));

    if stream_mode {
        let k_consumed = heap.alloc_str("consumed").map_err(heap_err)?;
        let k_remainder = heap.alloc_str("remainder").map_err(heap_err)?;
        let v_rem = if parsed.consumed >= raw.len() {
            heap.alloc_str("").map_err(heap_err)?
        } else {
            heap.alloc_str(String::from_utf8_lossy(&raw[parsed.consumed..]).into_owned())
                .map_err(heap_err)?
        };
        map.push((k_consumed, RedValue::from_int(parsed.consumed as i64)));
        map.push((k_remainder, v_rem));
    }

    heap.alloc_map(map).map_err(heap_err)
}

fn nif_http_parse_request(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("http_parse_request expects (raw_bytes)".to_string());
    }
    let raw = match &args[0] {
        DetachedValue::Str(s) => s.as_bytes(),
        DetachedValue::FrozenBin(b) => b.as_ref(),
        _ => return Err("http_parse_request expects string or FrozenBin".to_string()),
    };
    parse_http_bytes(raw, false)
}

fn nif_http_parse_stream(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("http_parse_stream expects (raw_bytes)".to_string());
    }
    let raw = match &args[0] {
        DetachedValue::Str(s) => s.as_bytes(),
        DetachedValue::FrozenBin(b) => b.as_ref(),
        _ => return Err("http_parse_stream expects string or FrozenBin".to_string()),
    };
    parse_http_bytes(raw, true)
}

fn nif_env_get(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("env_get expects (var_name)".to_string());
    }
    let key = match &args[0] {
        DetachedValue::Str(s) => s.as_str(),
        DetachedValue::FrozenBin(b) => {
            std::str::from_utf8(b.as_ref()).map_err(|_| "env_get key must be UTF-8".to_string())?
        }
        _ => return Err("env_get expects string key".to_string()),
    };
    match std::env::var(key) {
        Ok(val) => Ok(DetachedValue::Str(val)),
        Err(_) => Ok(DetachedValue::Imm(RED_NIL)),
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod crypto_sys {
    use core::ffi::c_void;

    const KCCHMAC_ALG_SHA256: u32 = 2;

    extern "C" {
        fn CC_SHA256(data: *const c_void, len: u32, md: *mut u8) -> *mut u8;
        fn CCHmac(
            algorithm: u32,
            key: *const c_void,
            key_length: usize,
            data: *const c_void,
            data_length: usize,
            mac_out: *mut u8,
        );
        fn arc4random_buf(buf: *mut c_void, nbytes: usize);
    }

    pub fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
        let len = u32::try_from(data.len()).map_err(|_| "sha256 input too large".to_string())?;
        let mut out = [0u8; 32];
        let ptr = if data.is_empty() {
            core::ptr::NonNull::<u8>::dangling().as_ptr() as *const c_void
        } else {
            data.as_ptr() as *const c_void
        };
        unsafe {
            CC_SHA256(ptr, len, out.as_mut_ptr());
        }
        Ok(out)
    }

    pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], String> {
        let mut out = [0u8; 32];
        let kptr = if key.is_empty() {
            core::ptr::NonNull::<u8>::dangling().as_ptr() as *const c_void
        } else {
            key.as_ptr() as *const c_void
        };
        let dptr = if data.is_empty() {
            core::ptr::NonNull::<u8>::dangling().as_ptr() as *const c_void
        } else {
            data.as_ptr() as *const c_void
        };
        unsafe {
            CCHmac(
                KCCHMAC_ALG_SHA256,
                kptr,
                key.len(),
                dptr,
                data.len(),
                out.as_mut_ptr(),
            );
        }
        Ok(out)
    }

    pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
        if !buf.is_empty() {
            unsafe {
                arc4random_buf(buf.as_mut_ptr() as *mut c_void, buf.len());
            }
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) mod crypto_sys {
    use core::ffi::{c_char, c_int, c_uint, c_void};
    use std::ffi::CString;
    use std::io::Read;
    use std::sync::OnceLock;

    use crate::sys::os;

    type Sha256Fn = unsafe extern "C" fn(d: *const u8, n: usize, md: *mut u8) -> *mut u8;
    type EvpSha256Fn = unsafe extern "C" fn() -> *const c_void;
    type HmacFn = unsafe extern "C" fn(
        evp_md: *const c_void,
        key: *const c_void,
        key_len: c_int,
        d: *const u8,
        n: usize,
        md: *mut u8,
        md_len: *mut c_uint,
    ) -> *mut u8;

    struct LibCryptoApi {
        sha256: Sha256Fn,
        evp_sha256: EvpSha256Fn,
        hmac: HmacFn,
    }

    static LIBCRYPTO: OnceLock<Result<LibCryptoApi, String>> = OnceLock::new();

    fn load_api() -> Result<&'static LibCryptoApi, String> {
        let res = LIBCRYPTO.get_or_init(|| {
            let candidates = ["libcrypto.so.3", "libcrypto.so.1.1", "libcrypto.so"];
            let mut handle = core::ptr::null_mut();
            for name in candidates {
                let c = CString::new(name).unwrap();
                let h = unsafe { os::dlopen(c.as_ptr(), os::RTLD_LAZY | os::RTLD_LOCAL) };
                if !h.is_null() {
                    handle = h;
                    break;
                }
            }
            if handle.is_null() {
                return Err("failed to load libcrypto.so".to_string());
            }
            let s1 = CString::new("SHA256").unwrap();
            let s2 = CString::new("EVP_sha256").unwrap();
            let s3 = CString::new("HMAC").unwrap();
            unsafe {
                let p1 = os::dlsym(handle, s1.as_ptr() as *const c_char);
                let p2 = os::dlsym(handle, s2.as_ptr() as *const c_char);
                let p3 = os::dlsym(handle, s3.as_ptr() as *const c_char);
                if p1.is_null() || p2.is_null() || p3.is_null() {
                    return Err("missing SHA256/HMAC symbols in libcrypto".to_string());
                }
                Ok(LibCryptoApi {
                    sha256: core::mem::transmute::<*mut c_void, Sha256Fn>(p1),
                    evp_sha256: core::mem::transmute::<*mut c_void, EvpSha256Fn>(p2),
                    hmac: core::mem::transmute::<*mut c_void, HmacFn>(p3),
                })
            }
        });
        res.as_ref().map_err(|e| e.clone())
    }

    pub fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
        let api = load_api()?;
        let mut out = [0u8; 32];
        unsafe {
            (api.sha256)(data.as_ptr(), data.len(), out.as_mut_ptr());
        }
        Ok(out)
    }

    pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], String> {
        let api = load_api()?;
        let mut out = [0u8; 32];
        let mut out_len: c_uint = 32;
        let klen = c_int::try_from(key.len()).map_err(|_| "hmac key too long".to_string())?;
        unsafe {
            let md = (api.evp_sha256)();
            (api.hmac)(
                md,
                key.as_ptr() as *const c_void,
                klen,
                data.as_ptr(),
                data.len(),
                out.as_mut_ptr(),
                &mut out_len,
            );
        }
        Ok(out)
    }

    pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
        f.read_exact(buf)
            .map_err(|e| format!("failed to read /dev/urandom: {e}"))?;
        Ok(())
    }
}

fn to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

fn extract_str_or_sym(v: &DetachedValue, fn_name: &str, idx: usize) -> Result<String, String> {
    match v {
        DetachedValue::Str(s) => Ok(s.clone()),
        DetachedValue::Imm(raw) => RedValue(*raw)
            .as_symbol()
            .and_then(symbol_name)
            .ok_or_else(|| format!("{fn_name}: arg {idx} must be String or Symbol")),
        _ => Err(format!("{fn_name}: arg {idx} must be String or Symbol")),
    }
}

fn nif_crypto_sha256(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("crypto_sha256 expects 1 argument (data)".to_string());
    }
    let s = extract_str_or_sym(&args[0], "crypto_sha256", 0)?;
    let digest = crypto_sys::sha256(s.as_bytes())?;
    Ok(DetachedValue::Str(to_hex_lower(&digest)))
}

fn nif_crypto_hmac_sha256(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 2 {
        return Err("crypto_hmac_sha256 expects 2 arguments (key, data)".to_string());
    }
    let key = extract_str_or_sym(&args[0], "crypto_hmac_sha256", 0)?;
    let data = extract_str_or_sym(&args[1], "crypto_hmac_sha256", 1)?;
    let mac = crypto_sys::hmac_sha256(key.as_bytes(), data.as_bytes())?;
    Ok(DetachedValue::Str(to_hex_lower(&mac)))
}

fn nif_crypto_random_hex(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("crypto_random_hex expects 1 integer argument (n_bytes)".to_string());
    }
    let n = match args[0] {
        DetachedValue::Imm(raw) => RedValue(raw)
            .as_int()
            .ok_or_else(|| "crypto_random_hex: argument must be Fixnum".to_string())?,
        _ => return Err("crypto_random_hex: argument must be Fixnum".to_string()),
    };
    if !(0..=65_536).contains(&n) {
        return Err("crypto_random_hex: n_bytes must be between 0 and 65536".to_string());
    }
    let mut buf = vec![0u8; n as usize];
    crypto_sys::random_bytes(&mut buf)?;
    Ok(DetachedValue::Str(to_hex_lower(&buf)))
}

// ---------------------------------------------------------------------------
// File / Dir NIFs (DirtyIo)
// ---------------------------------------------------------------------------

fn nif_fs_read(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("fs_read expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "fs_read", 0)?;
    let content = std::fs::read_to_string(&path).map_err(|e| format!("fs_read '{path}': {e}"))?;
    Ok(DetachedValue::Str(content))
}

fn nif_fs_write(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 2 {
        return Err("fs_write expects 2 arguments (path, content)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "fs_write", 0)?;
    let content = match &args[1] {
        DetachedValue::Str(s) => s.as_bytes().to_vec(),
        DetachedValue::FrozenBin(b) => b.to_vec(),
        other => other.display_string().into_bytes(),
    };
    let len = content.len() as i64;
    std::fs::write(&path, &content).map_err(|e| format!("fs_write '{path}': {e}"))?;
    Ok(DetachedValue::Imm(RedValue::from_int(len).0))
}

fn nif_fs_append(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    use std::io::Write;
    if args.len() != 2 {
        return Err("fs_append expects 2 arguments (path, content)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "fs_append", 0)?;
    let content = match &args[1] {
        DetachedValue::Str(s) => s.as_bytes().to_vec(),
        DetachedValue::FrozenBin(b) => b.to_vec(),
        other => other.display_string().into_bytes(),
    };
    let len = content.len() as i64;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("fs_append '{path}': {e}"))?;
    f.write_all(&content)
        .map_err(|e| format!("fs_append '{path}': {e}"))?;
    Ok(DetachedValue::Imm(RedValue::from_int(len).0))
}

fn nif_fs_exists(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("fs_exists expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "fs_exists", 0)?;
    let exists = std::path::Path::new(&path).exists();
    Ok(DetachedValue::Imm(RedValue::from_bool(exists).0))
}

fn nif_fs_delete(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("fs_delete expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "fs_delete", 0)?;
    std::fs::remove_file(&path).map_err(|e| format!("fs_delete '{path}': {e}"))?;
    Ok(DetachedValue::Imm(RED_TRUE))
}

fn nif_fs_stat(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("fs_stat expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "fs_stat", 0)?;
    let meta = std::fs::metadata(&path).map_err(|e| format!("fs_stat '{path}': {e}"))?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Ok(DetachedValue::Map(vec![
        (
            DetachedValue::Str("size".to_string()),
            DetachedValue::Imm(RedValue::from_int(meta.len() as i64).0),
        ),
        (
            DetachedValue::Str("is_file".to_string()),
            DetachedValue::Imm(RedValue::from_bool(meta.is_file()).0),
        ),
        (
            DetachedValue::Str("is_dir".to_string()),
            DetachedValue::Imm(RedValue::from_bool(meta.is_dir()).0),
        ),
        (
            DetachedValue::Str("mtime_ms".to_string()),
            DetachedValue::Imm(RedValue::from_int(mtime_ms).0),
        ),
    ]))
}

fn nif_dir_entries(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("dir_entries expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "dir_entries", 0)?;
    let rd = std::fs::read_dir(&path).map_err(|e| format!("dir_entries '{path}': {e}"))?;
    let mut names = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format!("dir_entries '{path}': {e}"))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(DetachedValue::Array(
        names.into_iter().map(DetachedValue::Str).collect(),
    ))
}

fn nif_dir_mkdir_p(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("dir_mkdir_p expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "dir_mkdir_p", 0)?;
    std::fs::create_dir_all(&path).map_err(|e| format!("dir_mkdir_p '{path}': {e}"))?;
    Ok(DetachedValue::Imm(RED_TRUE))
}

fn nif_dir_rmdir(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("dir_rmdir expects 1 argument (path)".to_string());
    }
    let path = extract_str_or_sym(&args[0], "dir_rmdir", 0)?;
    std::fs::remove_dir(&path).map_err(|e| format!("dir_rmdir '{path}': {e}"))?;
    Ok(DetachedValue::Imm(RED_TRUE))
}

// ---------------------------------------------------------------------------
// Time NIFs (Fast)
// ---------------------------------------------------------------------------

fn monotonic_now_ns() -> u128 {
    let mut ts = crate::sys::os::Timespec::default();
    let rc = unsafe { crate::sys::os::clock_gettime(crate::sys::os::CLOCK_MONOTONIC, &mut ts) };
    if rc == 0 {
        (ts.tv_sec.max(0) as u128) * 1_000_000_000u128 + (ts.tv_nsec.max(0) as u128)
    } else {
        0
    }
}

fn nif_time_now_ms(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("time_now_ms expects 0 arguments".to_string());
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    Ok(DetachedValue::Imm(RedValue::from_int(ms).0))
}

fn nif_time_now_f(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("time_now_f expects 0 arguments".to_string());
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    Ok(DetachedValue::Float(secs))
}

fn nif_time_monotonic_ms(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("time_monotonic_ms expects 0 arguments".to_string());
    }
    let ms = (monotonic_now_ns() / 1_000_000u128) as i64;
    Ok(DetachedValue::Imm(RedValue::from_int(ms).0))
}

fn nif_time_monotonic_us(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("time_monotonic_us expects 0 arguments".to_string());
    }
    let us = (monotonic_now_ns() / 1_000u128) as i64;
    Ok(DetachedValue::Imm(RedValue::from_int(us).0))
}

fn nif_time_monotonic_ns(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("time_monotonic_ns expects 0 arguments".to_string());
    }
    // RedValue fixnums are 63-bit signed integers (max ~9.2e18 ns ≈ 292 years uptime).
    let ns = (monotonic_now_ns() & 0x3FFF_FFFF_FFFF_FFFFu128) as i64;
    Ok(DetachedValue::Imm(RedValue::from_int(ns).0))
}

fn nif_time_monotonic_f(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("time_monotonic_f expects 0 arguments".to_string());
    }
    let secs = (monotonic_now_ns() as f64) * 1e-9;
    Ok(DetachedValue::Float(secs))
}

// ---------------------------------------------------------------------------
// Outbound HTTP / HTTPS Client NIF (DirtyIo)
// ---------------------------------------------------------------------------

struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    target: String,
    host_header: String,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("http_request: URL must start with http:// or https://".to_string());
    };
    let (authority, raw_target) = match rest.find(|c| c == '/' || c == '?' || c == '#') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let target = match raw_target.find('#') {
        Some(i) => &raw_target[..i],
        None => raw_target,
    };
    let target = if target.is_empty() {
        "/".to_string()
    } else if target.starts_with('?') {
        format!("/{target}")
    } else {
        target.to_string()
    };

    let default_port: u16 = if https { 443 } else { 80 };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open
            .find(']')
            .ok_or_else(|| "http_request: invalid IPv6 host".to_string())?;
        let h = after_open[..close].to_string();
        let rem = &after_open[close + 1..];
        let p = if let Some(ps) = rem.strip_prefix(':') {
            ps.parse::<u16>()
                .map_err(|_| "http_request: invalid port".to_string())?
        } else if rem.is_empty() {
            default_port
        } else {
            return Err("http_request: invalid authority".to_string());
        };
        (h, p)
    } else if let Some(colon) = authority.rfind(':') {
        let h = authority[..colon].to_string();
        let p = authority[colon + 1..]
            .parse::<u16>()
            .map_err(|_| "http_request: invalid port".to_string())?;
        (h, p)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err("http_request: empty host in URL".to_string());
    }
    let host_header = if host.contains(':') {
        if port == default_port {
            format!("[{host}]")
        } else {
            format!("[{host}]:{port}")
        }
    } else if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    Ok(ParsedUrl {
        https,
        host,
        port,
        target,
        host_header,
    })
}

enum HttpStream {
    Plain(std::net::TcpStream),
    Tls {
        tls: crate::tls::TlsConn,
        _tcp: std::net::TcpStream,
    },
}

impl HttpStream {
    fn write_all_bytes(&mut self, mut buf: &[u8]) -> Result<(), String> {
        use std::io::Write;
        match self {
            HttpStream::Plain(s) => s
                .write_all(buf)
                .map_err(|e| format!("http_request write: {e}")),
            HttpStream::Tls { tls, .. } => {
                while !buf.is_empty() {
                    match tls.write(buf) {
                        crate::tls::TlsIoResult::Ok(n) => buf = &buf[n..],
                        crate::tls::TlsIoResult::WantRead | crate::tls::TlsIoResult::WantWrite => {
                            std::thread::yield_now();
                        }
                        crate::tls::TlsIoResult::Eof => {
                            return Err("http_request TLS write EOF".to_string());
                        }
                        crate::tls::TlsIoResult::Error => {
                            return Err("http_request TLS write error".to_string());
                        }
                    }
                }
                Ok(())
            }
        }
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        use std::io::Read;
        match self {
            HttpStream::Plain(s) => s.read(buf).map_err(|e| format!("http_request read: {e}")),
            HttpStream::Tls { tls, .. } => loop {
                match tls.read(buf) {
                    crate::tls::TlsIoResult::Ok(n) => return Ok(n),
                    crate::tls::TlsIoResult::WantRead | crate::tls::TlsIoResult::WantWrite => {
                        std::thread::yield_now();
                    }
                    crate::tls::TlsIoResult::Eof => return Ok(0),
                    crate::tls::TlsIoResult::Error => {
                        return Err("http_request TLS read error".to_string());
                    }
                }
            },
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn detached_map_key_matches(k: &DetachedValue, name: &str) -> bool {
    match k {
        DetachedValue::Str(s) => s == name,
        DetachedValue::Imm(raw) => RedValue(*raw)
            .as_symbol()
            .and_then(symbol_name)
            .map(|s| s == name)
            .unwrap_or(false),
        _ => false,
    }
}

fn nif_http_request(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    use std::net::ToSocketAddrs;
    use std::os::unix::io::AsRawFd;
    use std::time::Duration;

    if args.len() < 2 || args.len() > 5 {
        return Err(
            "http_request expects 2..=5 arguments (method, url[, headers, body, opts])".to_string(),
        );
    }
    let method = extract_str_or_sym(&args[0], "http_request", 0)?.to_ascii_uppercase();
    let url = extract_str_or_sym(&args[1], "http_request", 1)?;
    let parsed = parse_http_url(&url)?;

    let mut req_headers: Vec<(String, String)> = Vec::new();
    if let Some(DetachedValue::Map(entries)) = args.get(2) {
        for (k, v) in entries {
            let ks = extract_str_or_sym(k, "http_request", 2)?;
            let vs = match v {
                DetachedValue::Str(s) => s.clone(),
                other => other.display_string(),
            };
            req_headers.push((ks, vs));
        }
    }

    let body = match args.get(3) {
        None | Some(DetachedValue::Imm(RED_NIL)) => String::new(),
        Some(DetachedValue::Str(s)) => s.clone(),
        Some(DetachedValue::FrozenBin(b)) => String::from_utf8_lossy(b).into_owned(),
        Some(other) => other.display_string(),
    };

    let mut timeout_ms: u64 = 15_000;
    let mut ca_file: Option<String> = None;
    let mut insecure = false;
    if let Some(DetachedValue::Map(opts)) = args.get(4) {
        for (k, v) in opts {
            if detached_map_key_matches(k, "timeout_ms") {
                if let DetachedValue::Imm(raw) = v {
                    if let Some(ms) = RedValue(*raw).as_int() {
                        if ms > 0 {
                            timeout_ms = ms as u64;
                        }
                    }
                }
            } else if detached_map_key_matches(k, "ca_file") {
                if let DetachedValue::Str(s) = v {
                    if !s.is_empty() {
                        ca_file = Some(s.clone());
                    }
                }
            } else if detached_map_key_matches(k, "insecure") {
                if let DetachedValue::Imm(raw) = v {
                    insecure = *raw == RED_TRUE;
                }
            }
        }
    }

    let timeout = Duration::from_millis(timeout_ms);
    let addr = format!("{}:{}", parsed.host, parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("http_request resolve '{}:{}': {e}", parsed.host, parsed.port))?
        .next()
        .ok_or_else(|| format!("http_request: no address for '{}'", parsed.host))?;
    let tcp = std::net::TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("http_request connect: {e}"))?;
    let _ = tcp.set_read_timeout(Some(timeout));
    let _ = tcp.set_write_timeout(Some(timeout));
    let _ = tcp.set_nodelay(true);

    let mut stream = if parsed.https {
        let ctx = crate::tls::TlsClientCtx::new_system(ca_file.as_deref(), !insecure)
            .map_err(|e| format!("http_request TLS ctx: {e}"))?;
        let mut tls = crate::tls::TlsConn::new_client(&ctx, tcp.as_raw_fd())
            .map_err(|e| format!("http_request TLS conn: {e}"))?;
        if parsed.host.parse::<std::net::IpAddr>().is_err() {
            let _ = tls.set_sni_hostname(&parsed.host);
        }
        loop {
            match tls.drive_handshake() {
                crate::tls::TlsHandshakeState::Done => break,
                crate::tls::TlsHandshakeState::WantRead
                | crate::tls::TlsHandshakeState::WantWrite => {
                    std::thread::yield_now();
                }
                crate::tls::TlsHandshakeState::Error => {
                    return Err("http_request TLS handshake failed".to_string());
                }
            }
        }
        HttpStream::Tls { tls, _tcp: tcp }
    } else {
        HttpStream::Plain(tcp)
    };

    let has_host = req_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("host"));
    let has_conn = req_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("connection"));
    let has_cl = req_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));

    let mut req = format!("{method} {} HTTP/1.1\r\n", parsed.target);
    if !has_host {
        req.push_str(&format!("Host: {}\r\n", parsed.host_header));
    }
    if !has_conn {
        req.push_str("Connection: close\r\n");
    }
    if !body.is_empty() && !has_cl {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in &req_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&body);

    stream.write_all_bytes(req.as_bytes())?;

    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        if let Some(idx) = find_header_end(&buf) {
            break idx;
        }
        let n = stream.read_some(&mut tmp)?;
        if n == 0 {
            return Err("http_request: unexpected EOF before response headers".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_str = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| "http_request: invalid header UTF-8".to_string())?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "http_request: missing status line".to_string())?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| format!("http_request: invalid status line '{status_line}'"))?;

    let mut resp_headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim().to_string();
            if kl == "content-length" {
                content_length = vt.parse::<usize>().ok();
            } else if kl == "transfer-encoding" && vt.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
            resp_headers.push((DetachedValue::Str(kl), DetachedValue::Str(vt)));
        }
    }

    let mut body_raw = buf[header_end + 4..].to_vec();
    let no_body = method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status);
    if !no_body {
        if is_chunked {
            const MAX_HTTP_BODY: usize = 16 * 1024 * 1024;
            body_raw = loop {
                if let Some((_, decoded)) = decode_chunked_body(&body_raw, MAX_HTTP_BODY)? {
                    break decoded;
                }
                let n = stream.read_some(&mut tmp)?;
                if n == 0 {
                    return Err("http_request: truncated chunked response body".to_string());
                }
                body_raw.extend_from_slice(&tmp[..n]);
            };
        } else if let Some(cl) = content_length {
            while body_raw.len() < cl {
                let n = stream.read_some(&mut tmp)?;
                if n == 0 {
                    break;
                }
                body_raw.extend_from_slice(&tmp[..n]);
            }
            body_raw.truncate(cl);
        } else {
            loop {
                let n = stream.read_some(&mut tmp)?;
                if n == 0 {
                    break;
                }
                body_raw.extend_from_slice(&tmp[..n]);
            }
        }
    } else {
        body_raw.clear();
    }

    let body_str = String::from_utf8_lossy(&body_raw).into_owned();
    Ok(DetachedValue::Map(vec![
        (
            DetachedValue::Str("status".to_string()),
            DetachedValue::Imm(RedValue::from_int(status).0),
        ),
        (
            DetachedValue::Str("headers".to_string()),
            DetachedValue::Map(resp_headers),
        ),
        (
            DetachedValue::Str("body".to_string()),
            DetachedValue::Str(body_str),
        ),
    ]))
}

pub(crate) struct NifRegistry {
    entries: Mutex<HashMap<String, (NifKind, NifFn)>>,
    _sqlite_store: Arc<SqliteStore>,
    _pg_store: Arc<crate::pg::PgStore>,
    _ffi_store: Arc<crate::ffi::FfiStore>,
}

impl NifRegistry {
    pub fn new_with_builtins() -> Self {
        let store = Arc::new(SqliteStore::new());
        let pg_store = Arc::new(crate::pg::PgStore::new());
        let ffi_store = Arc::new(crate::ffi::FfiStore::new());
        let reg = Self {
            entries: Mutex::new(HashMap::new()),
            _sqlite_store: Arc::clone(&store),
            _pg_store: Arc::clone(&pg_store),
            _ffi_store: Arc::clone(&ffi_store),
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

        reg.register(
            "json_parse",
            NifKind::Fast,
            Arc::new(|args| nif_json_parse(args)),
        );
        reg.register(
            "json_generate",
            NifKind::Fast,
            Arc::new(|args| nif_json_generate(args)),
        );
        reg.register(
            "http_parse_request",
            NifKind::Fast,
            Arc::new(|args| nif_http_parse_request(args)),
        );
        reg.register(
            "http_parse_stream",
            NifKind::Fast,
            Arc::new(|args| nif_http_parse_stream(args)),
        );
        reg.register("env_get", NifKind::Fast, Arc::new(|args| nif_env_get(args)));
        reg.register(
            "crypto_sha256",
            NifKind::Fast,
            Arc::new(|args| nif_crypto_sha256(args)),
        );
        reg.register(
            "crypto_hmac_sha256",
            NifKind::Fast,
            Arc::new(|args| nif_crypto_hmac_sha256(args)),
        );
        reg.register(
            "crypto_random_hex",
            NifKind::Fast,
            Arc::new(|args| nif_crypto_random_hex(args)),
        );
        reg.register("fs_read", NifKind::DirtyIo, Arc::new(nif_fs_read));
        reg.register("fs_write", NifKind::DirtyIo, Arc::new(nif_fs_write));
        reg.register("fs_append", NifKind::DirtyIo, Arc::new(nif_fs_append));
        reg.register("fs_exists", NifKind::DirtyIo, Arc::new(nif_fs_exists));
        reg.register("fs_delete", NifKind::DirtyIo, Arc::new(nif_fs_delete));
        reg.register("fs_stat", NifKind::DirtyIo, Arc::new(nif_fs_stat));
        reg.register("dir_entries", NifKind::DirtyIo, Arc::new(nif_dir_entries));
        reg.register("dir_mkdir_p", NifKind::DirtyIo, Arc::new(nif_dir_mkdir_p));
        reg.register("dir_rmdir", NifKind::DirtyIo, Arc::new(nif_dir_rmdir));
        reg.register("time_now_ms", NifKind::Fast, Arc::new(nif_time_now_ms));
        reg.register("time_now_f", NifKind::Fast, Arc::new(nif_time_now_f));
        reg.register(
            "time_monotonic_ms",
            NifKind::Fast,
            Arc::new(nif_time_monotonic_ms),
        );
        reg.register(
            "time_monotonic_us",
            NifKind::Fast,
            Arc::new(nif_time_monotonic_us),
        );
        reg.register(
            "time_monotonic_ns",
            NifKind::Fast,
            Arc::new(nif_time_monotonic_ns),
        );
        reg.register(
            "time_monotonic_f",
            NifKind::Fast,
            Arc::new(nif_time_monotonic_f),
        );
        reg.register(
            "http_request",
            NifKind::DirtyIo,
            Arc::new(nif_http_request),
        );
        crate::pg::register_pg_nifs(&reg, &pg_store);
        crate::ffi::register_ffi_nifs(&reg, &ffi_store);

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
