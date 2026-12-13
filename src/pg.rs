use core::ffi::{c_char, c_int, c_void};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::nif::{crypto_sys, NifKind, NifRegistry};
use crate::sys::os;
use crate::value::{
    intern_symbol, symbol_name, DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE,
};

const CONNECTION_OK: c_int = 0;
const PGRES_COMMAND_OK: c_int = 1;
const PGRES_TUPLES_OK: c_int = 2;

const OID_BOOL: u32 = 16;
const OID_INT8: u32 = 20;
const OID_INT2: u32 = 21;
const OID_INT4: u32 = 23;
const OID_FLOAT4: u32 = 700;
const OID_FLOAT8: u32 = 701;
const OID_NUMERIC: u32 = 1700;

struct LibpqApi {
    _handle: *mut c_void,
    connectdb: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    status: unsafe extern "C" fn(*mut c_void) -> c_int,
    error_message: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    finish: unsafe extern "C" fn(*mut c_void),
    exec: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    exec_params: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *const u32,
        *const *const c_char,
        *const c_int,
        *const c_int,
        c_int,
    ) -> *mut c_void,
    result_status: unsafe extern "C" fn(*mut c_void) -> c_int,
    result_error_message: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    ntuples: unsafe extern "C" fn(*mut c_void) -> c_int,
    nfields: unsafe extern "C" fn(*mut c_void) -> c_int,
    fname: unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char,
    ftype: unsafe extern "C" fn(*mut c_void, c_int) -> u32,
    getisnull: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    getvalue: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> *const c_char,
    clear: unsafe extern "C" fn(*mut c_void),
    _lib_version: unsafe extern "C" fn() -> c_int,
}

unsafe impl Send for LibpqApi {}
unsafe impl Sync for LibpqApi {}

static LIBPQ_API: OnceLock<Result<LibpqApi, String>> = OnceLock::new();

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &str) -> Result<T, String> {
    let cname = CString::new(name).map_err(|e| e.to_string())?;
    let sym = os::dlsym(handle, cname.as_ptr());
    if sym.is_null() {
        return Err(format!("libpq symbol '{name}' not found"));
    }
    Ok(core::mem::transmute_copy::<*mut c_void, T>(&sym))
}

fn libpq_api() -> Result<&'static LibpqApi, String> {
    let res = LIBPQ_API.get_or_init(|| unsafe {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(p) = std::env::var("RED_LIBPQ_PATH") {
            if !p.is_empty() {
                candidates.push(p);
            }
        }
        #[cfg(target_os = "macos")]
        candidates.extend(
            [
                "/opt/homebrew/opt/libpq/lib/libpq.dylib",
                "/opt/homebrew/lib/libpq.dylib",
                "/usr/local/opt/libpq/lib/libpq.dylib",
                "/usr/local/lib/libpq.dylib",
                "libpq.5.dylib",
                "libpq.dylib",
            ]
            .into_iter()
            .map(String::from),
        );
        #[cfg(target_os = "linux")]
        candidates.extend(["libpq.so.5", "libpq.so"].into_iter().map(String::from));

        let mut handle = core::ptr::null_mut();
        for cand in candidates {
            let Ok(cpath) = CString::new(cand) else {
                continue;
            };
            let h = os::dlopen(cpath.as_ptr(), os::RTLD_LAZY);
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err(
                "libpq dynamic library not found (install libpq or omit driver=libpq to use built-in wire v3)"
                    .to_string(),
            );
        }

        Ok(LibpqApi {
            _handle: handle,
            connectdb: load_sym(handle, "PQconnectdb")?,
            status: load_sym(handle, "PQstatus")?,
            error_message: load_sym(handle, "PQerrorMessage")?,
            finish: load_sym(handle, "PQfinish")?,
            exec: load_sym(handle, "PQexec")?,
            exec_params: load_sym(handle, "PQexecParams")?,
            result_status: load_sym(handle, "PQresultStatus")?,
            result_error_message: load_sym(handle, "PQresultErrorMessage")?,
            ntuples: load_sym(handle, "PQntuples")?,
            nfields: load_sym(handle, "PQnfields")?,
            fname: load_sym(handle, "PQfname")?,
            ftype: load_sym(handle, "PQftype")?,
            getisnull: load_sym(handle, "PQgetisnull")?,
            getvalue: load_sym(handle, "PQgetvalue")?,
            clear: load_sym(handle, "PQclear")?,
            _lib_version: load_sym(handle, "PQlibVersion")?,
        })
    });
    match res {
        Ok(api) => Ok(api),
        Err(e) => Err(e.clone()),
    }
}

struct PgResultGuard {
    raw: *mut c_void,
    api: &'static LibpqApi,
}

impl Drop for PgResultGuard {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.api.clear)(self.raw) };
            self.raw = core::ptr::null_mut();
        }
    }
}

struct LibpqConn {
    raw: *mut c_void,
    api: &'static LibpqApi,
}

unsafe impl Send for LibpqConn {}

impl Drop for LibpqConn {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.api.finish)(self.raw) };
            self.raw = core::ptr::null_mut();
        }
    }
}

impl LibpqConn {
    fn connect(conninfo: &str) -> Result<Self, String> {
        let api = libpq_api()?;
        let cstr = CString::new(conninfo).map_err(|e| e.to_string())?;
        let raw = unsafe { (api.connectdb)(cstr.as_ptr()) };
        if raw.is_null() {
            return Err("PQconnectdb returned null".to_string());
        }
        let guard = Self { raw, api };
        let st = unsafe { (api.status)(raw) };
        if st != CONNECTION_OK {
            let msg = unsafe {
                let p = (api.error_message)(raw);
                if p.is_null() {
                    "PostgreSQL connection failed".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().trim().to_string()
                }
            };
            return Err(msg);
        }
        Ok(guard)
    }

    fn exec(&mut self, sql: &str) -> Result<(), String> {
        let csql = CString::new(sql).map_err(|e| e.to_string())?;
        let res_ptr = unsafe { (self.api.exec)(self.raw, csql.as_ptr()) };
        if res_ptr.is_null() {
            return Err(self.last_error());
        }
        let guard = PgResultGuard {
            raw: res_ptr,
            api: self.api,
        };
        let status = unsafe { (self.api.result_status)(guard.raw) };
        if status != PGRES_COMMAND_OK && status != PGRES_TUPLES_OK {
            return Err(self.result_error(guard.raw));
        }
        Ok(())
    }

    fn query(
        &mut self,
        sql: &str,
        params: &[Option<String>],
    ) -> Result<Vec<DetachedValue>, String> {
        let csql = CString::new(sql).map_err(|e| e.to_string())?;
        let mut c_params: Vec<Option<CString>> = Vec::with_capacity(params.len());
        let mut ptrs: Vec<*const c_char> = Vec::with_capacity(params.len());
        for p in params {
            match p {
                None => {
                    c_params.push(None);
                    ptrs.push(core::ptr::null());
                }
                Some(s) => {
                    let cs = CString::new(s.as_str()).map_err(|e| e.to_string())?;
                    ptrs.push(cs.as_ptr());
                    c_params.push(Some(cs));
                }
            }
        }
        let values_ptr = if ptrs.is_empty() {
            core::ptr::null()
        } else {
            ptrs.as_ptr()
        };
        let res_ptr = unsafe {
            (self.api.exec_params)(
                self.raw,
                csql.as_ptr(),
                params.len() as c_int,
                core::ptr::null(),
                values_ptr,
                core::ptr::null(),
                core::ptr::null(),
                0,
            )
        };
        drop(c_params);
        if res_ptr.is_null() {
            return Err(self.last_error());
        }
        let guard = PgResultGuard {
            raw: res_ptr,
            api: self.api,
        };
        let status = unsafe { (self.api.result_status)(guard.raw) };
        if status != PGRES_TUPLES_OK && status != PGRES_COMMAND_OK {
            return Err(self.result_error(guard.raw));
        }
        if status == PGRES_COMMAND_OK {
            return Ok(Vec::new());
        }

        let nrows = unsafe { (self.api.ntuples)(guard.raw) }.max(0) as usize;
        let ncols = unsafe { (self.api.nfields)(guard.raw) }.max(0) as usize;
        let mut col_meta = Vec::with_capacity(ncols);
        for c in 0..ncols {
            let name = unsafe {
                let p = (self.api.fname)(guard.raw, c as c_int);
                if p.is_null() {
                    format!("col_{c}")
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            let oid = unsafe { (self.api.ftype)(guard.raw, c as c_int) };
            col_meta.push((name, oid));
        }

        let mut rows = Vec::with_capacity(nrows);
        for r in 0..nrows {
            let mut entries = Vec::with_capacity(ncols);
            for (c, (cname, oid)) in col_meta.iter().enumerate() {
                let is_null = unsafe { (self.api.getisnull)(guard.raw, r as c_int, c as c_int) };
                let cell = if is_null != 0 {
                    DetachedValue::Imm(RED_NIL)
                } else {
                    let val_s = unsafe {
                        let p = (self.api.getvalue)(guard.raw, r as c_int, c as c_int);
                        if p.is_null() {
                            String::new()
                        } else {
                            CStr::from_ptr(p).to_string_lossy().into_owned()
                        }
                    };
                    decode_pg_field(*oid, &val_s)
                };
                entries.push((DetachedValue::Str(cname.clone()), cell));
            }
            rows.push(DetachedValue::Map(entries));
        }
        Ok(rows)
    }

    fn last_error(&self) -> String {
        unsafe {
            let p = (self.api.error_message)(self.raw);
            if p.is_null() {
                "libpq unknown error".to_string()
            } else {
                CStr::from_ptr(p).to_string_lossy().trim().to_string()
            }
        }
    }

    fn result_error(&self, res: *mut c_void) -> String {
        unsafe {
            let p = (self.api.result_error_message)(res);
            if p.is_null() {
                self.last_error()
            } else {
                CStr::from_ptr(p).to_string_lossy().trim().to_string()
            }
        }
    }
}

fn decode_pg_field(oid: u32, text: &str) -> DetachedValue {
    match oid {
        OID_BOOL => {
            let is_t = matches!(text, "t" | "true" | "1");
            DetachedValue::Imm(if is_t { RED_TRUE } else { RED_FALSE })
        }
        OID_INT2 | OID_INT4 | OID_INT8 => match text.parse::<i64>() {
            Ok(n) => {
                // Keep 63-bit signed Fixnum bounds intact.
                let min_fix = -(1i64 << 62);
                let max_fix = (1i64 << 62) - 1;
                if (min_fix..=max_fix).contains(&n) {
                    DetachedValue::Imm(RedValue::from_int(n).0)
                } else {
                    DetachedValue::Str(text.to_string())
                }
            }
            Err(_) => DetachedValue::Str(text.to_string()),
        },
        OID_FLOAT4 | OID_FLOAT8 | OID_NUMERIC => match text.parse::<f64>() {
            Ok(f) => DetachedValue::Float(f),
            Err(_) => DetachedValue::Str(text.to_string()),
        },
        _ => DetachedValue::Str(text.to_string()),
    }
}

#[derive(Clone, Debug)]
struct PgConnConfig {
    host: String,
    port: u16,
    user: String,
    password: String,
    dbname: String,
    driver_override: Option<String>,
    clean_conninfo: String,
}

fn url_decode_pg(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn format_kv_val(v: &str) -> String {
    if v.is_empty()
        || v.chars()
            .any(|c| c.is_whitespace() || c == '\'' || c == '\\')
    {
        let mut s = String::from("'");
        for ch in v.chars() {
            if ch == '\'' || ch == '\\' {
                s.push('\\');
            }
            s.push(ch);
        }
        s.push('\'');
        s
    } else {
        v.to_string()
    }
}

impl PgConnConfig {
    fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let mut host = "127.0.0.1".to_string();
        let mut port: u16 = 5432;
        let mut user = "postgres".to_string();
        let mut password = String::new();
        let mut dbname: Option<String> = None;
        let mut driver_override: Option<String> = None;
        let mut passthrough_kv: Vec<(String, String)> = Vec::new();

        if let Some(rest) = trimmed
            .strip_prefix("postgres://")
            .or_else(|| trimmed.strip_prefix("postgresql://"))
        {
            let (before_q, query_s) = match rest.split_once('?') {
                Some((a, q)) => (a, Some(q)),
                None => (rest, None),
            };
            let (authority, path_s) = match before_q.split_once('/') {
                Some((a, p)) => (a, Some(p)),
                None => (before_q, None),
            };
            let hostport = if let Some((userinfo, hp)) = authority.rsplit_once('@') {
                if let Some((u, pw)) = userinfo.split_once(':') {
                    if !u.is_empty() {
                        user = url_decode_pg(u);
                    }
                    password = url_decode_pg(pw);
                } else if !userinfo.is_empty() {
                    user = url_decode_pg(userinfo);
                }
                hp
            } else {
                authority
            };
            if !hostport.is_empty() {
                if let Some(bracketed) = hostport.strip_prefix('[') {
                    if let Some((h, after)) = bracketed.split_once(']') {
                        host = h.to_string();
                        if let Some(p_s) = after.strip_prefix(':') {
                            if !p_s.is_empty() {
                                port = p_s
                                    .parse::<u16>()
                                    .map_err(|_| format!("invalid pg port '{p_s}'"))?;
                            }
                        }
                    }
                } else if let Some((h, p_s)) = hostport.rsplit_once(':') {
                    if !h.is_empty() {
                        host = url_decode_pg(h);
                    }
                    if !p_s.is_empty() {
                        port = p_s
                            .parse::<u16>()
                            .map_err(|_| format!("invalid pg port '{p_s}'"))?;
                    }
                } else {
                    host = url_decode_pg(hostport);
                }
            }
            if let Some(p) = path_s {
                if !p.is_empty() {
                    dbname = Some(url_decode_pg(p));
                }
            }
            if let Some(q) = query_s {
                for pair in q.split('&') {
                    if pair.is_empty() {
                        continue;
                    }
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    let k_dec = url_decode_pg(k);
                    let v_dec = url_decode_pg(v);
                    if k_dec == "driver" {
                        driver_override = Some(v_dec);
                    } else if k_dec == "dbname" {
                        dbname = Some(v_dec);
                    } else if k_dec == "host" {
                        host = v_dec;
                    } else if k_dec == "port" {
                        port = v_dec
                            .parse::<u16>()
                            .map_err(|_| format!("invalid pg port '{v_dec}'"))?;
                    } else if k_dec == "user" {
                        user = v_dec;
                    } else if k_dec == "password" {
                        password = v_dec;
                    } else {
                        passthrough_kv.push((k_dec, v_dec));
                    }
                }
            }
        } else {
            let chars: Vec<char> = trimmed.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                if i >= chars.len() {
                    break;
                }
                let k_start = i;
                while i < chars.len() && chars[i] != '=' && !chars[i].is_whitespace() {
                    i += 1;
                }
                let key: String = chars[k_start..i].iter().collect();
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                if i >= chars.len() || chars[i] != '=' {
                    return Err(format!("invalid pg conninfo near '{key}'"));
                }
                i += 1;
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                let mut val = String::new();
                if i < chars.len() && chars[i] == '\'' {
                    i += 1;
                    while i < chars.len() {
                        if chars[i] == '\\' && i + 1 < chars.len() {
                            val.push(chars[i + 1]);
                            i += 2;
                        } else if chars[i] == '\'' {
                            i += 1;
                            break;
                        } else {
                            val.push(chars[i]);
                            i += 1;
                        }
                    }
                } else {
                    while i < chars.len() && !chars[i].is_whitespace() {
                        val.push(chars[i]);
                        i += 1;
                    }
                }
                match key.as_str() {
                    "host" => host = val,
                    "port" => {
                        port = val
                            .parse::<u16>()
                            .map_err(|_| format!("invalid pg port '{val}'"))?;
                    }
                    "user" => user = val,
                    "password" => password = val,
                    "dbname" => dbname = Some(val),
                    "driver" => driver_override = Some(val),
                    _ => passthrough_kv.push((key, val)),
                }
            }
        }

        let db = dbname.unwrap_or_else(|| user.clone());
        let mut clean_parts = vec![
            format!("host={}", format_kv_val(&host)),
            format!("port={port}"),
            format!("user={}", format_kv_val(&user)),
            format!("dbname={}", format_kv_val(&db)),
        ];
        if !password.is_empty() {
            clean_parts.push(format!("password={}", format_kv_val(&password)));
        }
        for (k, v) in passthrough_kv {
            clean_parts.push(format!("{k}={}", format_kv_val(&v)));
        }

        Ok(Self {
            host,
            port,
            user,
            password,
            dbname: db,
            driver_override,
            clean_conninfo: clean_parts.join(" "),
        })
    }
}

const B64_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHA[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_ALPHA[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHA[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHA[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = b64_val(chunk[0]).ok_or_else(|| "invalid base64 char".to_string())?;
        let b = b64_val(chunk[1]).ok_or_else(|| "invalid base64 char".to_string())?;
        let c = if chunk[2] == b'=' {
            0
        } else {
            b64_val(chunk[2]).ok_or_else(|| "invalid base64 char".to_string())?
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            b64_val(chunk[3]).ok_or_else(|| "invalid base64 char".to_string())?
        };
        let v = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);
        out.push(((v >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' {
            out.push(((v >> 8) & 0xFF) as u8);
        }
        if chunk[3] != b'=' {
            out.push((v & 0xFF) as u8);
        }
    }
    Ok(out)
}

pub(crate) fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<[u8; 32], String> {
    if iterations == 0 || iterations > 1_000_000 {
        return Err(format!("invalid SCRAM iteration count {iterations}"));
    }
    let mut msg = Vec::with_capacity(salt.len() + 4);
    msg.extend_from_slice(salt);
    msg.extend_from_slice(&1u32.to_be_bytes());
    let mut u = crypto_sys::hmac_sha256(password, &msg)?;
    let mut dk = u;
    for _ in 1..iterations {
        u = crypto_sys::hmac_sha256(password, &u)?;
        for j in 0..32 {
            dk[j] ^= u[j];
        }
    }
    Ok(dk)
}

fn push_pg_msg(out: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    out.push(tag);
    let len = (payload.len() + 4) as i32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
}

fn read_pg_frame(stream: &mut TcpStream) -> Result<(u8, Vec<u8>), String> {
    let mut hdr = [0u8; 5];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| format!("pg socket read error: {e}"))?;
    let tag = hdr[0];
    let total_len = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
    if total_len < 4 || total_len > 64 * 1024 * 1024 {
        return Err(format!("invalid pg frame length {total_len}"));
    }
    let payload_len = (total_len - 4) as usize;
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        stream
            .read_exact(&mut payload)
            .map_err(|e| format!("pg socket payload error: {e}"))?;
    }
    Ok((tag, payload))
}

fn read_cstr_at(buf: &[u8], pos: &mut usize) -> Result<String, String> {
    let start = *pos;
    let rel_end = buf[start..]
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "unterminated pg cstring".to_string())?;
    let s = String::from_utf8_lossy(&buf[start..start + rel_end]).into_owned();
    *pos = start + rel_end + 1;
    Ok(s)
}

fn parse_pg_error_response(payload: &[u8]) -> String {
    let mut pos = 0usize;
    let mut message: Option<String> = None;
    let mut severity: Option<String> = None;
    while pos < payload.len() {
        let code = payload[pos];
        pos += 1;
        if code == 0 {
            break;
        }
        let Ok(val) = read_cstr_at(payload, &mut pos) else {
            break;
        };
        if code == b'M' {
            message = Some(val);
        } else if code == b'S' {
            severity = Some(val);
        }
    }
    match (severity, message) {
        (Some(s), Some(m)) => format!("{s}: {m}"),
        (_, Some(m)) => m,
        _ => "PostgreSQL error".to_string(),
    }
}

struct WirePgConn {
    stream: TcpStream,
}

impl Drop for WirePgConn {
    fn drop(&mut self) {
        let _ = self.stream.write_all(&[b'X', 0, 0, 0, 4]);
    }
}

impl WirePgConn {
    fn connect(cfg: &PgConnConfig) -> Result<Self, String> {
        let mut stream = TcpStream::connect((cfg.host.as_str(), cfg.port))
            .map_err(|e| format!("pg connect {}:{} failed: {e}", cfg.host, cfg.port))?;
        let _ = stream.set_nodelay(true);

        // StartupMessage (v3.0 = 196608)
        let mut body = Vec::with_capacity(128);
        body.extend_from_slice(&196_608u32.to_be_bytes());
        for (k, v) in [
            ("user", cfg.user.as_str()),
            ("database", cfg.dbname.as_str()),
            ("client_encoding", "UTF8"),
        ] {
            body.extend_from_slice(k.as_bytes());
            body.push(0);
            body.extend_from_slice(v.as_bytes());
            body.push(0);
        }
        body.push(0);
        let total = (body.len() + 4) as i32;
        let mut pkt = Vec::with_capacity(body.len() + 4);
        pkt.extend_from_slice(&total.to_be_bytes());
        pkt.extend_from_slice(&body);
        stream
            .write_all(&pkt)
            .and_then(|_| stream.flush())
            .map_err(|e| format!("pg startup write failed: {e}"))?;

        let mut scram_client_nonce: Option<String> = None;
        let mut scram_client_first_bare: Option<String> = None;
        let mut scram_expected_server_sig: Option<[u8; 32]> = None;
        let mut scram_verified = false;

        loop {
            let (tag, payload) = read_pg_frame(&mut stream)?;
            match tag {
                b'R' => {
                    if payload.len() < 4 {
                        return Err("malformed pg auth packet".to_string());
                    }
                    let auth_code =
                        i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    match auth_code {
                        0 => {
                            if scram_expected_server_sig.is_some() && !scram_verified {
                                return Err(
                                    "SCRAM-SHA-256 missing server final signature".to_string()
                                );
                            }
                        }
                        3 => {
                            let mut pw = Vec::with_capacity(cfg.password.len() + 1);
                            pw.extend_from_slice(cfg.password.as_bytes());
                            pw.push(0);
                            let mut msg = Vec::new();
                            push_pg_msg(&mut msg, b'p', &pw);
                            stream
                                .write_all(&msg)
                                .and_then(|_| stream.flush())
                                .map_err(|e| format!("pg password write failed: {e}"))?;
                        }
                        10 => {
                            let mut pos = 4usize;
                            let mut has_scram = false;
                            while pos < payload.len() {
                                let mech = read_cstr_at(&payload, &mut pos)?;
                                if mech.is_empty() {
                                    break;
                                }
                                if mech == "SCRAM-SHA-256" {
                                    has_scram = true;
                                }
                            }
                            if !has_scram {
                                return Err("server SASL does not offer SCRAM-SHA-256".to_string());
                            }
                            let mut raw_nonce = [0u8; 18];
                            crypto_sys::random_bytes(&mut raw_nonce)?;
                            let c_nonce = b64_encode(&raw_nonce);
                            let bare = format!("n=,r={c_nonce}");
                            let c_first = format!("n,,{bare}");
                            let mut sasl_init = Vec::with_capacity(32 + c_first.len());
                            sasl_init.extend_from_slice(b"SCRAM-SHA-256\0");
                            sasl_init.extend_from_slice(&(c_first.len() as i32).to_be_bytes());
                            sasl_init.extend_from_slice(c_first.as_bytes());
                            let mut msg = Vec::new();
                            push_pg_msg(&mut msg, b'p', &sasl_init);
                            stream
                                .write_all(&msg)
                                .and_then(|_| stream.flush())
                                .map_err(|e| format!("pg SASLInitial write failed: {e}"))?;
                            scram_client_nonce = Some(c_nonce);
                            scram_client_first_bare = Some(bare);
                        }
                        11 => {
                            let server_first = String::from_utf8_lossy(&payload[4..]).into_owned();
                            let c_nonce = scram_client_nonce
                                .as_deref()
                                .ok_or_else(|| "unexpected SASLContinue".to_string())?;
                            let bare = scram_client_first_bare
                                .as_deref()
                                .ok_or_else(|| "unexpected SASLContinue".to_string())?;

                            let mut r_val = None;
                            let mut s_val = None;
                            let mut i_val = None;
                            for part in server_first.split(',') {
                                if let Some(v) = part.strip_prefix("r=") {
                                    r_val = Some(v);
                                } else if let Some(v) = part.strip_prefix("s=") {
                                    s_val = Some(v);
                                } else if let Some(v) = part.strip_prefix("i=") {
                                    i_val = Some(v);
                                }
                            }
                            let full_nonce =
                                r_val.ok_or_else(|| "SCRAM server-first missing r=".to_string())?;
                            if !full_nonce.starts_with(c_nonce) {
                                return Err("SCRAM server nonce mismatch".to_string());
                            }
                            let salt_b64 =
                                s_val.ok_or_else(|| "SCRAM server-first missing s=".to_string())?;
                            let salt = b64_decode(salt_b64)?;
                            let iters: u32 = i_val
                                .ok_or_else(|| "SCRAM server-first missing i=".to_string())?
                                .parse()
                                .map_err(|_| "SCRAM invalid iteration count".to_string())?;

                            let salted = pbkdf2_hmac_sha256(cfg.password.as_bytes(), &salt, iters)?;
                            let client_key = crypto_sys::hmac_sha256(&salted, b"Client Key")?;
                            let stored_key = crypto_sys::sha256(&client_key)?;
                            let client_final_no_proof = format!("c=biws,r={full_nonce}");
                            let auth_msg = format!("{bare},{server_first},{client_final_no_proof}");
                            let client_sig =
                                crypto_sys::hmac_sha256(&stored_key, auth_msg.as_bytes())?;
                            let mut proof = [0u8; 32];
                            for k in 0..32 {
                                proof[k] = client_key[k] ^ client_sig[k];
                            }
                            let client_final =
                                format!("{client_final_no_proof},p={}", b64_encode(&proof));
                            let server_key = crypto_sys::hmac_sha256(&salted, b"Server Key")?;
                            let expected_sig =
                                crypto_sys::hmac_sha256(&server_key, auth_msg.as_bytes())?;
                            scram_expected_server_sig = Some(expected_sig);

                            let mut msg = Vec::new();
                            push_pg_msg(&mut msg, b'p', client_final.as_bytes());
                            stream
                                .write_all(&msg)
                                .and_then(|_| stream.flush())
                                .map_err(|e| format!("pg SASLResponse write failed: {e}"))?;
                        }
                        12 => {
                            let server_final = String::from_utf8_lossy(&payload[4..]).into_owned();
                            let expected = scram_expected_server_sig
                                .take()
                                .ok_or_else(|| "unexpected SASLFinal".to_string())?;
                            let sig_b64 = server_final
                                .split(',')
                                .find_map(|p| p.strip_prefix("v="))
                                .ok_or_else(|| "SCRAM server-final missing v=".to_string())?;
                            let got = b64_decode(sig_b64)?;
                            if got.len() != 32 {
                                return Err("SCRAM server signature length mismatch".to_string());
                            }
                            let mut diff = 0u8;
                            for k in 0..32 {
                                diff |= got[k] ^ expected[k];
                            }
                            if diff != 0 {
                                return Err(
                                    "SCRAM server signature verification failed".to_string()
                                );
                            }
                            scram_verified = true;
                        }
                        other => {
                            return Err(format!("unsupported PostgreSQL auth scheme {other}"));
                        }
                    }
                }
                b'S' | b'K' | b'N' => {}
                b'E' => return Err(parse_pg_error_response(&payload)),
                b'Z' => break,
                _ => {}
            }
        }

        Ok(Self { stream })
    }

    fn exec(&mut self, sql: &str) -> Result<(), String> {
        let mut body = Vec::with_capacity(sql.len() + 1);
        body.extend_from_slice(sql.as_bytes());
        body.push(0);
        let mut msg = Vec::new();
        push_pg_msg(&mut msg, b'Q', &body);
        self.stream
            .write_all(&msg)
            .and_then(|_| self.stream.flush())
            .map_err(|e| format!("pg exec write failed: {e}"))?;

        let mut err: Option<String> = None;
        loop {
            let (tag, payload) = read_pg_frame(&mut self.stream)?;
            match tag {
                b'E' => {
                    if err.is_none() {
                        err = Some(parse_pg_error_response(&payload));
                    }
                }
                b'Z' => break,
                _ => {}
            }
        }
        if let Some(e) = err {
            Err(e)
        } else {
            Ok(())
        }
    }

    fn query(
        &mut self,
        sql: &str,
        params: &[Option<String>],
    ) -> Result<Vec<DetachedValue>, String> {
        let mut wire = Vec::with_capacity(sql.len() + 128);

        // Parse ('P'): unnamed stmt "", sql, 0 param OIDs
        let mut parse_b = Vec::with_capacity(sql.len() + 4);
        parse_b.push(0);
        parse_b.extend_from_slice(sql.as_bytes());
        parse_b.push(0);
        parse_b.extend_from_slice(&0i16.to_be_bytes());
        push_pg_msg(&mut wire, b'P', &parse_b);

        // Bind ('B'): unnamed portal "", unnamed stmt "", 0 param fmt, N param values, 0 res fmt
        let mut bind_b = Vec::new();
        bind_b.push(0);
        bind_b.push(0);
        bind_b.extend_from_slice(&0i16.to_be_bytes());
        let n_params =
            i16::try_from(params.len()).map_err(|_| "pg_query: too many parameters".to_string())?;
        bind_b.extend_from_slice(&n_params.to_be_bytes());
        for p in params {
            match p {
                None => bind_b.extend_from_slice(&(-1i32).to_be_bytes()),
                Some(s) => {
                    bind_b.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    bind_b.extend_from_slice(s.as_bytes());
                }
            }
        }
        bind_b.extend_from_slice(&0i16.to_be_bytes());
        push_pg_msg(&mut wire, b'B', &bind_b);

        // Describe ('D') portal "", Execute ('E') portal "" all rows, Sync ('S')
        push_pg_msg(&mut wire, b'D', &[b'P', 0]);
        push_pg_msg(&mut wire, b'E', &[0, 0, 0, 0, 0]);
        push_pg_msg(&mut wire, b'S', &[]);

        self.stream
            .write_all(&wire)
            .and_then(|_| self.stream.flush())
            .map_err(|e| format!("pg query write failed: {e}"))?;

        let mut cols: Vec<(String, u32)> = Vec::new();
        let mut rows: Vec<DetachedValue> = Vec::new();
        let mut err: Option<String> = None;

        loop {
            let (tag, payload) = read_pg_frame(&mut self.stream)?;
            match tag {
                b'T' => {
                    if payload.len() < 2 {
                        return Err("malformed RowDescription".to_string());
                    }
                    let ncols = i16::from_be_bytes([payload[0], payload[1]]).max(0) as usize;
                    let mut pos = 2usize;
                    cols.clear();
                    for _ in 0..ncols {
                        let name = read_cstr_at(&payload, &mut pos)?;
                        if pos + 18 > payload.len() {
                            return Err("truncated RowDescription column metadata".to_string());
                        }
                        pos += 6; // skip table_oid (4) + attr_num (2)
                        let type_oid = u32::from_be_bytes([
                            payload[pos],
                            payload[pos + 1],
                            payload[pos + 2],
                            payload[pos + 3],
                        ]);
                        pos += 12; // type_oid (4) + type_size (2) + type_mod (4) + fmt (2)
                        cols.push((name, type_oid));
                    }
                }
                b'D' => {
                    if payload.len() < 2 {
                        return Err("malformed DataRow".to_string());
                    }
                    let ncols = i16::from_be_bytes([payload[0], payload[1]]).max(0) as usize;
                    let mut pos = 2usize;
                    let mut entries = Vec::with_capacity(ncols);
                    for c in 0..ncols {
                        if pos + 4 > payload.len() {
                            return Err("truncated DataRow field length".to_string());
                        }
                        let flen = i32::from_be_bytes([
                            payload[pos],
                            payload[pos + 1],
                            payload[pos + 2],
                            payload[pos + 3],
                        ]);
                        pos += 4;
                        let (cname, oid) = cols
                            .get(c)
                            .map(|(n, o)| (n.clone(), *o))
                            .unwrap_or_else(|| (format!("col_{c}"), 25));
                        let cell = if flen < 0 {
                            DetachedValue::Imm(RED_NIL)
                        } else {
                            let ul = flen as usize;
                            if pos + ul > payload.len() {
                                return Err("truncated DataRow field payload".to_string());
                            }
                            let text =
                                String::from_utf8_lossy(&payload[pos..pos + ul]).into_owned();
                            pos += ul;
                            decode_pg_field(oid, &text)
                        };
                        entries.push((DetachedValue::Str(cname), cell));
                    }
                    rows.push(DetachedValue::Map(entries));
                }
                b'E' => {
                    if err.is_none() {
                        err = Some(parse_pg_error_response(&payload));
                    }
                }
                b'Z' => break,
                _ => {}
            }
        }

        if let Some(e) = err {
            Err(e)
        } else {
            Ok(rows)
        }
    }
}

enum PgConn {
    Libpq(LibpqConn),
    Wire(WirePgConn),
}

impl PgConn {
    fn connect(raw_conninfo: &str) -> Result<Self, String> {
        let cfg = PgConnConfig::parse(raw_conninfo)?;
        let env_driver = std::env::var("RED_PG_DRIVER").ok();
        let mode = cfg
            .driver_override
            .as_deref()
            .or(env_driver.as_deref())
            .unwrap_or("auto");

        match mode {
            "wire" => Ok(PgConn::Wire(WirePgConn::connect(&cfg)?)),
            "libpq" => Ok(PgConn::Libpq(LibpqConn::connect(&cfg.clean_conninfo)?)),
            "auto" => {
                if libpq_api().is_ok() {
                    Ok(PgConn::Libpq(LibpqConn::connect(&cfg.clean_conninfo)?))
                } else {
                    Ok(PgConn::Wire(WirePgConn::connect(&cfg)?))
                }
            }
            other => Err(format!(
                "unknown pg driver '{other}' (use auto, libpq, or wire)"
            )),
        }
    }

    fn exec(&mut self, sql: &str) -> Result<(), String> {
        match self {
            PgConn::Libpq(c) => c.exec(sql),
            PgConn::Wire(c) => c.exec(sql),
        }
    }

    fn query(
        &mut self,
        sql: &str,
        params: &[Option<String>],
    ) -> Result<Vec<DetachedValue>, String> {
        match self {
            PgConn::Libpq(c) => c.query(sql, params),
            PgConn::Wire(c) => c.query(sql, params),
        }
    }
}

struct PgPool {
    conns: Mutex<VecDeque<PgConn>>,
    cv: Condvar,
}

impl PgPool {
    fn open(conninfo: &str, size: usize) -> Result<Self, String> {
        let n = size.clamp(1, 32);
        let mut q = VecDeque::with_capacity(n);
        for _ in 0..n {
            q.push_back(PgConn::connect(conninfo)?);
        }
        Ok(Self {
            conns: Mutex::new(q),
            cv: Condvar::new(),
        })
    }

    fn with_conn<R>(&self, f: impl FnOnce(&mut PgConn) -> R) -> R {
        let conn = {
            let mut q = self.conns.lock().unwrap();
            loop {
                if let Some(c) = q.pop_front() {
                    break c;
                }
                q = self.cv.wait(q).unwrap();
            }
        };
        struct ReturnGuard<'a> {
            pool: &'a PgPool,
            conn: Option<PgConn>,
        }
        impl Drop for ReturnGuard<'_> {
            fn drop(&mut self) {
                if let Some(c) = self.conn.take() {
                    let mut q = self.pool.conns.lock().unwrap();
                    q.push_back(c);
                    self.pool.cv.notify_one();
                }
            }
        }
        let mut guard = ReturnGuard {
            pool: self,
            conn: Some(conn),
        };
        f(guard.conn.as_mut().unwrap())
    }
}

pub(crate) struct PgStore {
    next_id: AtomicU64,
    conns: Mutex<HashMap<u64, Arc<Mutex<PgConn>>>>,
    pools: Mutex<HashMap<u64, Arc<PgPool>>>,
}

impl PgStore {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
            pools: Mutex::new(HashMap::new()),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

fn detached_to_id(v: &DetachedValue, label: &str) -> Result<u64, String> {
    match v {
        DetachedValue::Imm(raw) => match RedValue(*raw).as_int() {
            Some(n) if n > 0 => Ok(n as u64),
            _ => Err(format!("{label}: expected positive integer handle")),
        },
        _ => Err(format!("{label}: expected positive integer handle")),
    }
}

fn detached_to_str(v: &DetachedValue, label: &str) -> Result<String, String> {
    match v {
        DetachedValue::Str(s) => Ok(s.clone()),
        DetachedValue::FrozenBin(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        DetachedValue::Imm(raw) => match RedValue(*raw).as_symbol().and_then(symbol_name) {
            Some(s) => Ok(s),
            None => Err(format!("{label}: expected string")),
        },
        _ => Err(format!("{label}: expected string")),
    }
}

fn detached_to_pg_param(v: &DetachedValue) -> Result<Option<String>, String> {
    match v {
        DetachedValue::Imm(raw) => {
            let rv = RedValue(*raw);
            if rv.is_nil() {
                Ok(None)
            } else if *raw == RED_TRUE {
                Ok(Some("true".to_string()))
            } else if *raw == RED_FALSE {
                Ok(Some("false".to_string()))
            } else if let Some(n) = rv.as_int() {
                Ok(Some(n.to_string()))
            } else if let Some(s) = rv.as_symbol().and_then(symbol_name) {
                Ok(Some(s))
            } else {
                Err("unsupported PG parameter value".to_string())
            }
        }
        DetachedValue::Float(f) => Ok(Some(f.to_string())),
        DetachedValue::Str(s) => Ok(Some(s.clone())),
        DetachedValue::FrozenBin(b) => Ok(Some(String::from_utf8_lossy(b).into_owned())),
        _ => Err("unsupported complex PG parameter value".to_string()),
    }
}

fn ok_sym() -> DetachedValue {
    DetachedValue::Imm(RedValue::from_symbol(intern_symbol("ok")).0)
}

fn nif_pg_driver(args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if !args.is_empty() {
        return Err("pg_driver takes 0 arguments".to_string());
    }
    let use_wire = std::env::var("RED_PG_DRIVER")
        .ok()
        .is_some_and(|v| v == "wire");
    if !use_wire && libpq_api().is_ok() {
        Ok(DetachedValue::Str("libpq".to_string()))
    } else {
        Ok(DetachedValue::Str("wire_v3".to_string()))
    }
}

fn nif_pg_connect(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("pg_connect expects (conninfo)".to_string());
    }
    let conninfo = detached_to_str(&args[0], "pg_connect conninfo")?;
    let conn = PgConn::connect(&conninfo)?;
    let id = store.alloc_id();
    store
        .conns
        .lock()
        .unwrap()
        .insert(id, Arc::new(Mutex::new(conn)));
    Ok(DetachedValue::Imm(RedValue::from_int(id as i64).0))
}

fn nif_pg_exec(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 2 {
        return Err("pg_exec expects (conn_id, sql)".to_string());
    }
    let id = detached_to_id(&args[0], "pg_exec conn_id")?;
    let sql = detached_to_str(&args[1], "pg_exec sql")?;
    let conn_arc = store
        .conns
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("invalid pg conn_id {id}"))?;
    let mut conn = conn_arc.lock().unwrap();
    conn.exec(&sql)?;
    Ok(ok_sym())
}

fn nif_pg_query(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() < 2 {
        return Err("pg_query expects (conn_id, sql, ...params)".to_string());
    }
    let id = detached_to_id(&args[0], "pg_query conn_id")?;
    let sql = detached_to_str(&args[1], "pg_query sql")?;
    let mut params = Vec::with_capacity(args.len() - 2);
    for p in &args[2..] {
        params.push(detached_to_pg_param(p)?);
    }
    let conn_arc = store
        .conns
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("invalid pg conn_id {id}"))?;
    let mut conn = conn_arc.lock().unwrap();
    let rows = conn.query(&sql, &params)?;
    Ok(DetachedValue::Array(rows))
}

fn nif_pg_close(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("pg_close expects (conn_id)".to_string());
    }
    let id = detached_to_id(&args[0], "pg_close conn_id")?;
    let removed = store.conns.lock().unwrap().remove(&id).is_some();
    Ok(DetachedValue::Imm(if removed {
        RED_TRUE
    } else {
        RED_FALSE
    }))
}

fn nif_pg_pool_open(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.is_empty() || args.len() > 2 {
        return Err("pg_pool_open expects (conninfo, pool_size?)".to_string());
    }
    let conninfo = detached_to_str(&args[0], "pg_pool_open conninfo")?;
    let size = if let Some(sz_v) = args.get(1) {
        match sz_v {
            DetachedValue::Imm(raw) => RedValue(*raw)
                .as_int()
                .ok_or_else(|| "pg_pool_open: pool_size must be integer".to_string())?
                .max(1) as usize,
            _ => return Err("pg_pool_open: pool_size must be integer".to_string()),
        }
    } else {
        4
    };
    let pool = PgPool::open(&conninfo, size)?;
    let id = store.alloc_id();
    store.pools.lock().unwrap().insert(id, Arc::new(pool));
    Ok(DetachedValue::Imm(RedValue::from_int(id as i64).0))
}

fn nif_pg_pool_exec(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 2 {
        return Err("pg_pool_exec expects (pool_id, sql)".to_string());
    }
    let id = detached_to_id(&args[0], "pg_pool_exec pool_id")?;
    let sql = detached_to_str(&args[1], "pg_pool_exec sql")?;
    let pool = store
        .pools
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("invalid pg pool_id {id}"))?;
    pool.with_conn(|c| c.exec(&sql))?;
    Ok(ok_sym())
}

fn nif_pg_pool_query(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() < 2 {
        return Err("pg_pool_query expects (pool_id, sql, ...params)".to_string());
    }
    let id = detached_to_id(&args[0], "pg_pool_query pool_id")?;
    let sql = detached_to_str(&args[1], "pg_pool_query sql")?;
    let mut params = Vec::with_capacity(args.len() - 2);
    for p in &args[2..] {
        params.push(detached_to_pg_param(p)?);
    }
    let pool = store
        .pools
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("invalid pg pool_id {id}"))?;
    let rows = pool.with_conn(|c| c.query(&sql, &params))?;
    Ok(DetachedValue::Array(rows))
}

fn nif_pg_pool_close(store: &PgStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("pg_pool_close expects (pool_id)".to_string());
    }
    let id = detached_to_id(&args[0], "pg_pool_close pool_id")?;
    let removed = store.pools.lock().unwrap().remove(&id).is_some();
    Ok(DetachedValue::Imm(if removed {
        RED_TRUE
    } else {
        RED_FALSE
    }))
}

pub(crate) fn register_pg_nifs(reg: &NifRegistry, store: &Arc<PgStore>) {
    reg.register(
        "pg_driver",
        NifKind::Fast,
        Arc::new(|args| nif_pg_driver(args)),
    );

    let s = Arc::clone(store);
    reg.register(
        "pg_connect",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_pg_connect(&s, args)),
    );
    let s = Arc::clone(store);
    reg.register(
        "pg_exec",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_pg_exec(&s, args)),
    );
    let s = Arc::clone(store);
    reg.register(
        "pg_query",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_pg_query(&s, args)),
    );
    let s = Arc::clone(store);
    reg.register(
        "pg_close",
        NifKind::Fast,
        Arc::new(move |args| nif_pg_close(&s, args)),
    );

    let s = Arc::clone(store);
    reg.register(
        "pg_pool_open",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_pg_pool_open(&s, args)),
    );
    let s = Arc::clone(store);
    reg.register(
        "pg_pool_exec",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_pg_pool_exec(&s, args)),
    );
    let s = Arc::clone(store);
    reg.register(
        "pg_pool_query",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_pg_pool_query(&s, args)),
    );
    let s = Arc::clone(store);
    reg.register(
        "pg_pool_close",
        NifKind::Fast,
        Arc::new(move |args| nif_pg_pool_close(&s, args)),
    );
}
