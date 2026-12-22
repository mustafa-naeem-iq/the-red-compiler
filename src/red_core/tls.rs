use core::ffi::{c_char, c_int, c_void};
use std::ffi::CString;
use std::io;
use std::sync::OnceLock;

use crate::sys::os;

const SSL_FILETYPE_PEM: c_int = 1;
const SSL_VERIFY_NONE: c_int = 0;
const SSL_VERIFY_PEER: c_int = 1;
const SSL_ERROR_WANT_READ: c_int = 2;
const SSL_ERROR_WANT_WRITE: c_int = 3;
const SSL_ERROR_ZERO_RETURN: c_int = 6;
const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
const TLSEXT_NAMETYPE_HOST_NAME: core::ffi::c_long = 0;

type TlsMethodFn = unsafe extern "C" fn() -> *const c_void;
type SslCtxNewFn = unsafe extern "C" fn(method: *const c_void) -> *mut c_void;
type SslCtxFreeFn = unsafe extern "C" fn(ctx: *mut c_void);
type SslCtxUseFileFn =
    unsafe extern "C" fn(ctx: *mut c_void, file: *const c_char, typ: c_int) -> c_int;
type SslCtxCheckKeyFn = unsafe extern "C" fn(ctx: *mut c_void) -> c_int;
type SslCtxSetVerifyFn =
    unsafe extern "C" fn(ctx: *mut c_void, mode: c_int, callback: *const c_void);
type SslCtxLoadVerifyLocationsFn =
    unsafe extern "C" fn(ctx: *mut c_void, ca_file: *const c_char, ca_path: *const c_char) -> c_int;
type SslCtxSetDefaultVerifyPathsFn = unsafe extern "C" fn(ctx: *mut c_void) -> c_int;
type SslCtrlFn = unsafe extern "C" fn(
    ssl: *mut c_void,
    cmd: c_int,
    larg: core::ffi::c_long,
    parg: *mut c_void,
) -> core::ffi::c_long;
type SslNewFn = unsafe extern "C" fn(ctx: *mut c_void) -> *mut c_void;
type SslFreeFn = unsafe extern "C" fn(ssl: *mut c_void);
type SslSetFdFn = unsafe extern "C" fn(ssl: *mut c_void, fd: c_int) -> c_int;
type SslSetStateFn = unsafe extern "C" fn(ssl: *mut c_void);
type SslDoHandshakeFn = unsafe extern "C" fn(ssl: *mut c_void) -> c_int;
type SslReadFn = unsafe extern "C" fn(ssl: *mut c_void, buf: *mut c_void, num: c_int) -> c_int;
type SslWriteFn = unsafe extern "C" fn(ssl: *mut c_void, buf: *const c_void, num: c_int) -> c_int;
type SslShutdownFn = unsafe extern "C" fn(ssl: *mut c_void) -> c_int;
type SslGetErrorFn = unsafe extern "C" fn(ssl: *mut c_void, ret: c_int) -> c_int;

struct OpenSslApi {
    tls_server_method: TlsMethodFn,
    tls_client_method: TlsMethodFn,
    ssl_ctx_new: SslCtxNewFn,
    ssl_ctx_free: SslCtxFreeFn,
    ssl_ctx_use_cert_file: SslCtxUseFileFn,
    ssl_ctx_use_key_file: SslCtxUseFileFn,
    ssl_ctx_check_private_key: SslCtxCheckKeyFn,
    ssl_ctx_set_verify: SslCtxSetVerifyFn,
    ssl_ctx_load_verify_locations: SslCtxLoadVerifyLocationsFn,
    ssl_ctx_set_default_verify_paths: SslCtxSetDefaultVerifyPathsFn,
    ssl_ctrl: SslCtrlFn,
    ssl_new: SslNewFn,
    ssl_free: SslFreeFn,
    ssl_set_fd: SslSetFdFn,
    ssl_set_accept_state: SslSetStateFn,
    ssl_set_connect_state: SslSetStateFn,
    ssl_do_handshake: SslDoHandshakeFn,
    ssl_read: SslReadFn,
    ssl_write: SslWriteFn,
    ssl_shutdown: SslShutdownFn,
    ssl_get_error: SslGetErrorFn,
}

unsafe impl Send for OpenSslApi {}
unsafe impl Sync for OpenSslApi {}

static OPENSSL_API: OnceLock<Result<OpenSslApi, String>> = OnceLock::new();

unsafe fn sym(handle: *mut c_void, name: &str) -> Result<*mut c_void, String> {
    let c = CString::new(name).unwrap();
    let ptr = os::dlsym(handle, c.as_ptr() as *const c_char);
    if ptr.is_null() {
        Err(format!("missing OpenSSL symbol '{name}'"))
    } else {
        Ok(ptr)
    }
}

fn load_openssl() -> Result<&'static OpenSslApi, io::Error> {
    let res = OPENSSL_API.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let candidates = [
            "/opt/homebrew/opt/openssl@3/lib/libssl.dylib",
            "/usr/local/opt/openssl@3/lib/libssl.dylib",
            "libssl.3.dylib",
            "libssl.dylib",
        ];
        #[cfg(not(target_os = "macos"))]
        let candidates = ["libssl.so.3", "libssl.so.1.1", "libssl.so"];

        let mut handle = core::ptr::null_mut();
        for path in candidates {
            let c = CString::new(path).unwrap();
            let h = unsafe { os::dlopen(c.as_ptr(), os::RTLD_LAZY | os::RTLD_LOCAL) };
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err("failed to dynamically load OpenSSL libssl".to_string());
        }

        unsafe {
            Ok(OpenSslApi {
                tls_server_method: core::mem::transmute::<*mut c_void, TlsMethodFn>(sym(
                    handle,
                    "TLS_server_method",
                )?),
                tls_client_method: core::mem::transmute::<*mut c_void, TlsMethodFn>(sym(
                    handle,
                    "TLS_client_method",
                )?),
                ssl_ctx_new: core::mem::transmute::<*mut c_void, SslCtxNewFn>(sym(
                    handle,
                    "SSL_CTX_new",
                )?),
                ssl_ctx_free: core::mem::transmute::<*mut c_void, SslCtxFreeFn>(sym(
                    handle,
                    "SSL_CTX_free",
                )?),
                ssl_ctx_use_cert_file: core::mem::transmute::<*mut c_void, SslCtxUseFileFn>(sym(
                    handle,
                    "SSL_CTX_use_certificate_file",
                )?),
                ssl_ctx_use_key_file: core::mem::transmute::<*mut c_void, SslCtxUseFileFn>(sym(
                    handle,
                    "SSL_CTX_use_PrivateKey_file",
                )?),
                ssl_ctx_check_private_key: core::mem::transmute::<*mut c_void, SslCtxCheckKeyFn>(
                    sym(handle, "SSL_CTX_check_private_key")?,
                ),
                ssl_ctx_set_verify: core::mem::transmute::<*mut c_void, SslCtxSetVerifyFn>(sym(
                    handle,
                    "SSL_CTX_set_verify",
                )?),
                ssl_ctx_load_verify_locations: core::mem::transmute::<
                    *mut c_void,
                    SslCtxLoadVerifyLocationsFn,
                >(sym(
                    handle,
                    "SSL_CTX_load_verify_locations",
                )?),
                ssl_ctx_set_default_verify_paths: core::mem::transmute::<
                    *mut c_void,
                    SslCtxSetDefaultVerifyPathsFn,
                >(sym(
                    handle,
                    "SSL_CTX_set_default_verify_paths",
                )?),
                ssl_ctrl: core::mem::transmute::<*mut c_void, SslCtrlFn>(sym(handle, "SSL_ctrl")?),
                ssl_new: core::mem::transmute::<*mut c_void, SslNewFn>(sym(handle, "SSL_new")?),
                ssl_free: core::mem::transmute::<*mut c_void, SslFreeFn>(sym(handle, "SSL_free")?),
                ssl_set_fd: core::mem::transmute::<*mut c_void, SslSetFdFn>(sym(
                    handle,
                    "SSL_set_fd",
                )?),
                ssl_set_accept_state: core::mem::transmute::<*mut c_void, SslSetStateFn>(sym(
                    handle,
                    "SSL_set_accept_state",
                )?),
                ssl_set_connect_state: core::mem::transmute::<*mut c_void, SslSetStateFn>(sym(
                    handle,
                    "SSL_set_connect_state",
                )?),
                ssl_do_handshake: core::mem::transmute::<*mut c_void, SslDoHandshakeFn>(sym(
                    handle,
                    "SSL_do_handshake",
                )?),
                ssl_read: core::mem::transmute::<*mut c_void, SslReadFn>(sym(handle, "SSL_read")?),
                ssl_write: core::mem::transmute::<*mut c_void, SslWriteFn>(sym(
                    handle,
                    "SSL_write",
                )?),
                ssl_shutdown: core::mem::transmute::<*mut c_void, SslShutdownFn>(sym(
                    handle,
                    "SSL_shutdown",
                )?),
                ssl_get_error: core::mem::transmute::<*mut c_void, SslGetErrorFn>(sym(
                    handle,
                    "SSL_get_error",
                )?),
            })
        }
    });
    res.as_ref()
        .map_err(|e| io::Error::new(io::ErrorKind::Unsupported, e.clone()))
}

pub(crate) struct TlsServerCtx {
    raw: *mut c_void,
    api: &'static OpenSslApi,
}

unsafe impl Send for TlsServerCtx {}
unsafe impl Sync for TlsServerCtx {}

impl TlsServerCtx {
    pub fn from_pem_files(cert_path: &str, key_path: &str) -> io::Result<Self> {
        let api = load_openssl()?;
        let cert_c = CString::new(cert_path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid cert path"))?;
        let key_c = CString::new(key_path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid key path"))?;
        unsafe {
            let method = (api.tls_server_method)();
            let ctx = (api.ssl_ctx_new)(method);
            if ctx.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "SSL_CTX_new returned null",
                ));
            }
            if (api.ssl_ctx_use_cert_file)(ctx, cert_c.as_ptr(), SSL_FILETYPE_PEM) != 1 {
                (api.ssl_ctx_free)(ctx);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("failed to load TLS cert file '{cert_path}'"),
                ));
            }
            if (api.ssl_ctx_use_key_file)(ctx, key_c.as_ptr(), SSL_FILETYPE_PEM) != 1 {
                (api.ssl_ctx_free)(ctx);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("failed to load TLS private key file '{key_path}'"),
                ));
            }
            if (api.ssl_ctx_check_private_key)(ctx) != 1 {
                (api.ssl_ctx_free)(ctx);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "TLS cert and private key do not match",
                ));
            }
            Ok(Self { raw: ctx, api })
        }
    }
}

impl Drop for TlsServerCtx {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.api.ssl_ctx_free)(self.raw);
            }
            self.raw = core::ptr::null_mut();
        }
    }
}

pub(crate) struct TlsClientCtx {
    raw: *mut c_void,
    api: &'static OpenSslApi,
}

unsafe impl Send for TlsClientCtx {}
unsafe impl Sync for TlsClientCtx {}

impl TlsClientCtx {
    pub fn new(ca_cert_path: Option<&str>) -> io::Result<Self> {
        let api = load_openssl()?;
        unsafe {
            let method = (api.tls_client_method)();
            let ctx = (api.ssl_ctx_new)(method);
            if ctx.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "SSL_CTX_new (client) returned null",
                ));
            }
            if let Some(ca_path) = ca_cert_path {
                let ca_c = CString::new(ca_path).map_err(|_| {
                    (api.ssl_ctx_free)(ctx);
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid CA cert path")
                })?;
                if (api.ssl_ctx_load_verify_locations)(ctx, ca_c.as_ptr(), core::ptr::null()) != 1 {
                    (api.ssl_ctx_free)(ctx);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("failed to load CA cert file '{ca_path}'"),
                    ));
                }
                (api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_PEER, core::ptr::null());
            } else {
                (api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_NONE, core::ptr::null());
            }
            Ok(Self { raw: ctx, api })
        }
    }

    pub fn new_system(ca_file: Option<&str>, verify_peer: bool) -> io::Result<Self> {
        let api = load_openssl()?;
        unsafe {
            let method = (api.tls_client_method)();
            let ctx = (api.ssl_ctx_new)(method);
            if ctx.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "SSL_CTX_new (client) returned null",
                ));
            }
            if !verify_peer {
                (api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_NONE, core::ptr::null());
            } else if let Some(ca_path) = ca_file {
                let ca_c = CString::new(ca_path).map_err(|_| {
                    (api.ssl_ctx_free)(ctx);
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid CA cert path")
                })?;
                if (api.ssl_ctx_load_verify_locations)(ctx, ca_c.as_ptr(), core::ptr::null()) != 1 {
                    (api.ssl_ctx_free)(ctx);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("failed to load CA cert file '{ca_path}'"),
                    ));
                }
                (api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_PEER, core::ptr::null());
            } else {
                let _ = (api.ssl_ctx_set_default_verify_paths)(ctx);
                (api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_PEER, core::ptr::null());
            }
            Ok(Self { raw: ctx, api })
        }
    }
}

impl Drop for TlsClientCtx {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.api.ssl_ctx_free)(self.raw);
            }
            self.raw = core::ptr::null_mut();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TlsHandshakeState {
    Done,
    WantRead,
    WantWrite,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TlsIoResult {
    Ok(usize),
    WantRead,
    WantWrite,
    Eof,
    Error,
}

pub(crate) struct TlsConn {
    ssl: *mut c_void,
    api: &'static OpenSslApi,
    handshake_done: bool,
    io_error: bool,
}

unsafe impl Send for TlsConn {}

impl TlsConn {
    pub fn new_server(ctx: &TlsServerCtx, fd: c_int) -> io::Result<Self> {
        unsafe {
            let ssl = (ctx.api.ssl_new)(ctx.raw);
            if ssl.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "SSL_new returned null",
                ));
            }
            if (ctx.api.ssl_set_fd)(ssl, fd) != 1 {
                (ctx.api.ssl_free)(ssl);
                return Err(io::Error::new(io::ErrorKind::Other, "SSL_set_fd failed"));
            }
            (ctx.api.ssl_set_accept_state)(ssl);
            Ok(Self {
                ssl,
                api: ctx.api,
                handshake_done: false,
                io_error: false,
            })
        }
    }

    pub fn new_client(ctx: &TlsClientCtx, fd: c_int) -> io::Result<Self> {
        unsafe {
            let ssl = (ctx.api.ssl_new)(ctx.raw);
            if ssl.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "SSL_new (client) returned null",
                ));
            }
            if (ctx.api.ssl_set_fd)(ssl, fd) != 1 {
                (ctx.api.ssl_free)(ssl);
                return Err(io::Error::new(io::ErrorKind::Other, "SSL_set_fd failed"));
            }
            (ctx.api.ssl_set_connect_state)(ssl);
            Ok(Self {
                ssl,
                api: ctx.api,
                handshake_done: false,
                io_error: false,
            })
        }
    }

    pub fn is_handshake_done(&self) -> bool {
        self.handshake_done
    }

    pub fn set_sni_hostname(&mut self, host: &str) -> io::Result<()> {
        let c = CString::new(host)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid SNI hostname"))?;
        let rc = unsafe {
            (self.api.ssl_ctrl)(
                self.ssl,
                SSL_CTRL_SET_TLSEXT_HOSTNAME,
                TLSEXT_NAMETYPE_HOST_NAME,
                c.as_ptr() as *mut c_void,
            )
        };
        if rc == 1 {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Other,
                format!("SSL_set_tlsext_host_name failed for '{host}'"),
            ))
        }
    }

    pub fn drive_handshake(&mut self) -> TlsHandshakeState {
        if self.handshake_done {
            return TlsHandshakeState::Done;
        }
        unsafe {
            let rc = (self.api.ssl_do_handshake)(self.ssl);
            if rc == 1 {
                self.handshake_done = true;
                return TlsHandshakeState::Done;
            }
            match (self.api.ssl_get_error)(self.ssl, rc) {
                SSL_ERROR_WANT_READ => TlsHandshakeState::WantRead,
                SSL_ERROR_WANT_WRITE => TlsHandshakeState::WantWrite,
                _ => {
                    self.io_error = true;
                    TlsHandshakeState::Error
                }
            }
        }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> TlsIoResult {
        if buf.is_empty() {
            return TlsIoResult::Ok(0);
        }
        let max_len = buf.len().min(c_int::MAX as usize) as c_int;
        unsafe {
            let rc = (self.api.ssl_read)(self.ssl, buf.as_mut_ptr() as *mut c_void, max_len);
            if rc > 0 {
                return TlsIoResult::Ok(rc as usize);
            }
            match (self.api.ssl_get_error)(self.ssl, rc) {
                SSL_ERROR_WANT_READ => TlsIoResult::WantRead,
                SSL_ERROR_WANT_WRITE => TlsIoResult::WantWrite,
                SSL_ERROR_ZERO_RETURN => TlsIoResult::Eof,
                _ => {
                    self.io_error = true;
                    TlsIoResult::Error
                }
            }
        }
    }

    pub fn write(&mut self, buf: &[u8]) -> TlsIoResult {
        if buf.is_empty() {
            return TlsIoResult::Ok(0);
        }
        let max_len = buf.len().min(c_int::MAX as usize) as c_int;
        unsafe {
            let rc = (self.api.ssl_write)(self.ssl, buf.as_ptr() as *const c_void, max_len);
            if rc > 0 {
                return TlsIoResult::Ok(rc as usize);
            }
            match (self.api.ssl_get_error)(self.ssl, rc) {
                SSL_ERROR_WANT_READ => TlsIoResult::WantRead,
                SSL_ERROR_WANT_WRITE => TlsIoResult::WantWrite,
                SSL_ERROR_ZERO_RETURN => TlsIoResult::Eof,
                _ => {
                    self.io_error = true;
                    TlsIoResult::Error
                }
            }
        }
    }
}

impl Drop for TlsConn {
    fn drop(&mut self) {
        if !self.ssl.is_null() {
            unsafe {
                if self.handshake_done && !self.io_error {
                    // Best-effort unidirectional TLS close_notify before the underlying TcpStream fd closes.
                    let _ = (self.api.ssl_shutdown)(self.ssl);
                }
                (self.api.ssl_free)(self.ssl);
            }
            self.ssl = core::ptr::null_mut();
        }
    }
}
