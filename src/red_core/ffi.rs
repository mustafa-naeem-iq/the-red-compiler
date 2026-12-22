use core::ffi::{c_char, c_void};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::nif::{NifKind, NifRegistry};
use crate::sys::os;
use crate::value::{symbol_name, DetachedValue, RedValue, RED_NIL};

/// Ref-counted dynamic library handle. `dlclose` runs strictly when the last
/// `Arc<FfiLib>` (including any in-flight `DirtyIo` call) drops.
struct FfiLib {
    handle: *mut c_void,
    owned: bool,
}

unsafe impl Send for FfiLib {}
unsafe impl Sync for FfiLib {}

impl Drop for FfiLib {
    fn drop(&mut self) {
        if self.owned && !self.handle.is_null() {
            unsafe {
                let _ = os::dlclose(self.handle);
            }
            self.handle = core::ptr::null_mut();
        }
    }
}

struct FfiSymbol {
    _lib: Arc<FfiLib>,
    ptr: *mut c_void,
}

unsafe impl Send for FfiSymbol {}
unsafe impl Sync for FfiSymbol {}

pub(crate) struct FfiStore {
    next_id: AtomicU64,
    libs: Mutex<HashMap<u64, Arc<FfiLib>>>,
    syms: Mutex<HashMap<u64, Arc<FfiSymbol>>>,
}

impl FfiStore {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            libs: Mutex::new(HashMap::new()),
            syms: Mutex::new(HashMap::new()),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FfiType {
    Void,
    Bool,
    I32,
    I64,
    U32,
    U64,
    F64,
    CStr,
    Ptr,
}

impl FfiType {
    fn parse(v: &DetachedValue, label: &str) -> Result<Self, String> {
        let s = match v {
            DetachedValue::Str(s) => s.clone(),
            DetachedValue::FrozenBin(b) => core::str::from_utf8(b)
                .map(|x| x.to_string())
                .map_err(|_| format!("{label}: invalid UTF-8 type name"))?,
            DetachedValue::Imm(raw) => match RedValue(*raw).as_symbol() {
                Some(sym_id) => symbol_name(sym_id)
                    .ok_or_else(|| format!("{label}: unknown symbol id {sym_id}"))?,
                None => return Err(format!("{label}: expected type string or symbol")),
            },
            _ => return Err(format!("{label}: expected type string or symbol")),
        };
        match s.as_str() {
            "void" => Ok(Self::Void),
            "bool" => Ok(Self::Bool),
            "i32" | "int" => Ok(Self::I32),
            "i64" | "long" => Ok(Self::I64),
            "u32" | "uint" => Ok(Self::U32),
            "u64" | "ulong" | "size_t" => Ok(Self::U64),
            "f64" | "double" => Ok(Self::F64),
            "str" | "cstr" | "string" => Ok(Self::CStr),
            "ptr" | "pointer" | "bytes" => Ok(Self::Ptr),
            other => Err(format!("ffi: unsupported C ABI type '{other}'")),
        }
    }
}

fn detached_to_str(val: &DetachedValue, label: &str) -> Result<String, String> {
    match val {
        DetachedValue::Str(s) => Ok(s.clone()),
        DetachedValue::FrozenBin(b) => core::str::from_utf8(b)
            .map(|s| s.to_string())
            .map_err(|_| format!("{label}: expected valid UTF-8 string")),
        DetachedValue::Imm(raw) => match RedValue(*raw).as_symbol() {
            Some(sym_id) => symbol_name(sym_id)
                .ok_or_else(|| format!("{label}: unknown symbol id {sym_id}")),
            None => Err(format!("{label}: expected string or symbol")),
        },
        _ => Err(format!("{label}: expected string or symbol")),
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

fn last_dlerror(fallback: &str) -> String {
    unsafe {
        let p = os::dlerror();
        if p.is_null() {
            fallback.to_string()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

fn marshal_int_arg(
    val: &DetachedValue,
    ty: FfiType,
    cstrings: &mut Vec<CString>,
    label: &str,
) -> Result<u64, String> {
    match ty {
        FfiType::Bool => match val {
            DetachedValue::Imm(raw) => Ok(u64::from(RedValue(*raw).is_ruby_truthy())),
            _ => Ok(1),
        },
        FfiType::I32 | FfiType::I64 | FfiType::U32 | FfiType::U64 => match val {
            DetachedValue::Imm(raw) => {
                if let Some(n) = RedValue(*raw).as_int() {
                    Ok(match ty {
                        FfiType::I32 => (n as i32) as i64 as u64,
                        FfiType::U32 => (n as u32) as u64,
                        _ => n as u64,
                    })
                } else if *raw == RED_NIL {
                    Ok(0)
                } else {
                    Err(format!("{label}: expected integer"))
                }
            }
            _ => Err(format!("{label}: expected integer")),
        },
        FfiType::CStr => match val {
            DetachedValue::Imm(raw) if *raw == RED_NIL => Ok(0),
            DetachedValue::Str(s) => {
                let cs = CString::new(s.as_str())
                    .map_err(|_| format!("{label}: string contains interior NUL byte"))?;
                let ptr = cs.as_ptr() as usize as u64;
                cstrings.push(cs);
                Ok(ptr)
            }
            DetachedValue::FrozenBin(b) => {
                let cs = CString::new(b.as_ref())
                    .map_err(|_| format!("{label}: bytes contain interior NUL byte"))?;
                let ptr = cs.as_ptr() as usize as u64;
                cstrings.push(cs);
                Ok(ptr)
            }
            _ => Err(format!("{label}: expected string, bytes, or nil")),
        },
        FfiType::Ptr => match val {
            DetachedValue::Imm(raw) if *raw == RED_NIL => Ok(0),
            DetachedValue::Imm(raw) => match RedValue(*raw).as_int() {
                Some(n) => Ok(n as u64),
                None => Err(format!("{label}: expected pointer integer or nil")),
            },
            DetachedValue::FrozenBin(b) => Ok(b.as_ptr() as usize as u64),
            DetachedValue::Str(s) => Ok(s.as_ptr() as usize as u64),
            _ => Err(format!("{label}: expected pointer integer, bytes, or nil")),
        },
        FfiType::Void | FfiType::F64 => Err(format!("{label}: unexpected type {ty:?}")),
    }
}

fn marshal_f64_arg(val: &DetachedValue, label: &str) -> Result<f64, String> {
    match val {
        DetachedValue::Float(f) => Ok(*f),
        DetachedValue::Imm(raw) => {
            let rv = RedValue(*raw);
            if let Some(f) = rv.as_flonum() {
                Ok(f)
            } else if let Some(n) = rv.as_int() {
                Ok(n as f64)
            } else {
                Err(format!("{label}: expected float or integer"))
            }
        }
        _ => Err(format!("{label}: expected float or integer")),
    }
}

fn f64_to_detached(f: f64) -> DetachedValue {
    RedValue::from_flonum(f)
        .map(|rv| DetachedValue::Imm(rv.0))
        .unwrap_or(DetachedValue::Float(f))
}

fn unmarshal_int_ret(raw: u64, ret_ty: FfiType) -> DetachedValue {
    match ret_ty {
        FfiType::Void => DetachedValue::Imm(RED_NIL),
        FfiType::Bool => DetachedValue::Imm(RedValue::from_bool(raw != 0).0),
        FfiType::I32 => DetachedValue::Imm(RedValue::from_int((raw as i32) as i64).0),
        FfiType::I64 => DetachedValue::Imm(RedValue::from_int(raw as i64).0),
        FfiType::U32 => DetachedValue::Imm(RedValue::from_int((raw as u32) as i64).0),
        FfiType::U64 | FfiType::Ptr => DetachedValue::Imm(RedValue::from_int(raw as i64).0),
        FfiType::CStr => {
            let ptr = raw as usize as *const c_char;
            if ptr.is_null() {
                DetachedValue::Imm(RED_NIL)
            } else {
                let s = unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned();
                DetachedValue::Str(s)
            }
        }
        FfiType::F64 => f64_to_detached(f64::from_bits(raw)),
    }
}

fn nif_ffi_open(store: &FfiStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("ffi_open expects (path)".to_string());
    }
    let path = detached_to_str(&args[0], "ffi_open")?;
    let lib = if path.is_empty() || path == "default" {
        Arc::new(FfiLib {
            handle: os::RTLD_DEFAULT,
            owned: false,
        })
    } else {
        let cpath = CString::new(path.as_str())
            .map_err(|_| "ffi_open: path contains interior NUL byte".to_string())?;
        let handle = unsafe { os::dlopen(cpath.as_ptr(), os::RTLD_LAZY | os::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!(
                "ffi_open failed for '{path}': {}",
                last_dlerror("dlopen returned NULL")
            ));
        }
        Arc::new(FfiLib {
            handle,
            owned: true,
        })
    };
    let id = store.alloc_id();
    store.libs.lock().unwrap().insert(id, lib);
    Ok(DetachedValue::Imm(RedValue::from_int(id as i64).0))
}

fn nif_ffi_sym(store: &FfiStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 2 {
        return Err("ffi_sym expects (lib_handle, symbol_name)".to_string());
    }
    let lib_id = detached_to_id(&args[0], "ffi_sym")?;
    let sym_name = detached_to_str(&args[1], "ffi_sym")?;
    let lib = store
        .libs
        .lock()
        .unwrap()
        .get(&lib_id)
        .cloned()
        .ok_or_else(|| format!("ffi_sym: library handle {lib_id} not found or closed"))?;
    let cname = CString::new(sym_name.as_str())
        .map_err(|_| "ffi_sym: symbol name contains interior NUL byte".to_string())?;
    let ptr = unsafe { os::dlsym(lib.handle, cname.as_ptr()) };
    if ptr.is_null() {
        return Err(format!(
            "ffi_sym failed for '{sym_name}': {}",
            last_dlerror("symbol not found")
        ));
    }
    let sym_id = store.alloc_id();
    store
        .syms
        .lock()
        .unwrap()
        .insert(sym_id, Arc::new(FfiSymbol { _lib: lib, ptr }));
    Ok(DetachedValue::Imm(RedValue::from_int(sym_id as i64).0))
}

fn nif_ffi_close(store: &FfiStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 1 {
        return Err("ffi_close expects (lib_handle)".to_string());
    }
    let lib_id = detached_to_id(&args[0], "ffi_close")?;
    let removed = store.libs.lock().unwrap().remove(&lib_id).is_some();
    Ok(DetachedValue::Imm(RedValue::from_bool(removed).0))
}

fn nif_ffi_call(store: &FfiStore, args: &[DetachedValue]) -> Result<DetachedValue, String> {
    if args.len() != 4 {
        return Err("ffi_call expects (sym_handle, ret_type, arg_types, args)".to_string());
    }
    let sym_id = detached_to_id(&args[0], "ffi_call")?;
    let ret_ty = FfiType::parse(&args[1], "ffi_call ret_type")?;
    let arg_types_raw = match &args[2] {
        DetachedValue::Array(items) => items,
        _ => return Err("ffi_call: arg_types must be an array".to_string()),
    };
    let call_args_raw = match &args[3] {
        DetachedValue::Array(items) => items,
        _ => return Err("ffi_call: args must be an array".to_string()),
    };
    if arg_types_raw.len() != call_args_raw.len() {
        return Err(format!(
            "ffi_call: arg_types len ({}) != args len ({})",
            arg_types_raw.len(),
            call_args_raw.len()
        ));
    }
    if arg_types_raw.len() > 4 {
        return Err("ffi_call: supports up to 4 arguments".to_string());
    }

    let mut arg_types = Vec::with_capacity(arg_types_raw.len());
    for (i, t) in arg_types_raw.iter().enumerate() {
        let parsed = FfiType::parse(t, &format!("ffi_call arg_types[{i}]"))?;
        if parsed == FfiType::Void {
            return Err("ffi_call: void cannot be an argument type".to_string());
        }
        arg_types.push(parsed);
    }

    let sym = store
        .syms
        .lock()
        .unwrap()
        .get(&sym_id)
        .cloned()
        .ok_or_else(|| format!("ffi_call: symbol handle {sym_id} not found"))?;
    let ptr = sym.ptr;

    let any_float_arg = arg_types.iter().any(|&t| t == FfiType::F64);
    let all_float_args = !arg_types.is_empty() && arg_types.iter().all(|&t| t == FfiType::F64);

    if any_float_arg {
        if !all_float_args || arg_types.len() > 3 {
            return Err(
                "ffi_call: floating-point signatures currently support 1..=3 all-f64 arguments"
                    .to_string(),
            );
        }
        let mut fargs = [0.0f64; 3];
        for (i, a) in call_args_raw.iter().enumerate() {
            fargs[i] = marshal_f64_arg(a, &format!("ffi_call args[{i}]"))?;
        }
        unsafe {
            match ret_ty {
                FfiType::F64 => {
                    let res = match arg_types.len() {
                        1 => {
                            let f: unsafe extern "C" fn(f64) -> f64 =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0])
                        }
                        2 => {
                            let f: unsafe extern "C" fn(f64, f64) -> f64 =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0], fargs[1])
                        }
                        _ => {
                            let f: unsafe extern "C" fn(f64, f64, f64) -> f64 =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0], fargs[1], fargs[2])
                        }
                    };
                    return Ok(f64_to_detached(res));
                }
                FfiType::I32 | FfiType::I64 | FfiType::U32 | FfiType::U64 | FfiType::Bool => {
                    let raw = match arg_types.len() {
                        1 => {
                            let f: unsafe extern "C" fn(f64) -> u64 =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0])
                        }
                        2 => {
                            let f: unsafe extern "C" fn(f64, f64) -> u64 =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0], fargs[1])
                        }
                        _ => {
                            let f: unsafe extern "C" fn(f64, f64, f64) -> u64 =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0], fargs[1], fargs[2])
                        }
                    };
                    return Ok(unmarshal_int_ret(raw, ret_ty));
                }
                FfiType::Void => {
                    match arg_types.len() {
                        1 => {
                            let f: unsafe extern "C" fn(f64) = core::mem::transmute_copy(&ptr);
                            f(fargs[0]);
                        }
                        2 => {
                            let f: unsafe extern "C" fn(f64, f64) = core::mem::transmute_copy(&ptr);
                            f(fargs[0], fargs[1]);
                        }
                        _ => {
                            let f: unsafe extern "C" fn(f64, f64, f64) =
                                core::mem::transmute_copy(&ptr);
                            f(fargs[0], fargs[1], fargs[2]);
                        }
                    }
                    return Ok(DetachedValue::Imm(RED_NIL));
                }
                _ => {
                    return Err(format!(
                        "ffi_call: unsupported return type {ret_ty:?} for f64 signature"
                    ));
                }
            }
        }
    }

    let mut cstrings = Vec::new();
    let mut iargs = [0u64; 4];
    for (i, (&ty, val)) in arg_types.iter().zip(call_args_raw.iter()).enumerate() {
        iargs[i] = marshal_int_arg(val, ty, &mut cstrings, &format!("ffi_call args[{i}]"))?;
    }

    unsafe {
        if ret_ty == FfiType::F64 {
            let res = match arg_types.len() {
                0 => {
                    let f: unsafe extern "C" fn() -> f64 = core::mem::transmute_copy(&ptr);
                    f()
                }
                1 => {
                    let f: unsafe extern "C" fn(u64) -> f64 = core::mem::transmute_copy(&ptr);
                    f(iargs[0])
                }
                2 => {
                    let f: unsafe extern "C" fn(u64, u64) -> f64 = core::mem::transmute_copy(&ptr);
                    f(iargs[0], iargs[1])
                }
                3 => {
                    let f: unsafe extern "C" fn(u64, u64, u64) -> f64 =
                        core::mem::transmute_copy(&ptr);
                    f(iargs[0], iargs[1], iargs[2])
                }
                _ => {
                    let f: unsafe extern "C" fn(u64, u64, u64, u64) -> f64 =
                        core::mem::transmute_copy(&ptr);
                    f(iargs[0], iargs[1], iargs[2], iargs[3])
                }
            };
            return Ok(f64_to_detached(res));
        }
        let raw = match arg_types.len() {
            0 => {
                let f: unsafe extern "C" fn() -> u64 = core::mem::transmute_copy(&ptr);
                f()
            }
            1 => {
                let f: unsafe extern "C" fn(u64) -> u64 = core::mem::transmute_copy(&ptr);
                f(iargs[0])
            }
            2 => {
                let f: unsafe extern "C" fn(u64, u64) -> u64 = core::mem::transmute_copy(&ptr);
                f(iargs[0], iargs[1])
            }
            3 => {
                let f: unsafe extern "C" fn(u64, u64, u64) -> u64 = core::mem::transmute_copy(&ptr);
                f(iargs[0], iargs[1], iargs[2])
            }
            _ => {
                let f: unsafe extern "C" fn(u64, u64, u64, u64) -> u64 =
                    core::mem::transmute_copy(&ptr);
                f(iargs[0], iargs[1], iargs[2], iargs[3])
            }
        };
        Ok(unmarshal_int_ret(raw, ret_ty))
    }
}

pub(crate) fn register_ffi_nifs(reg: &NifRegistry, store: &Arc<FfiStore>) {
    let s_open = Arc::clone(store);
    reg.register(
        "ffi_open",
        NifKind::Fast,
        Arc::new(move |args| nif_ffi_open(&s_open, args)),
    );

    let s_sym = Arc::clone(store);
    reg.register(
        "ffi_sym",
        NifKind::Fast,
        Arc::new(move |args| nif_ffi_sym(&s_sym, args)),
    );

    let s_call = Arc::clone(store);
    reg.register(
        "ffi_call",
        NifKind::DirtyIo,
        Arc::new(move |args| nif_ffi_call(&s_call, args)),
    );

    let s_close = Arc::clone(store);
    reg.register(
        "ffi_close",
        NifKind::Fast,
        Arc::new(move |args| nif_ffi_close(&s_close, args)),
    );
}
