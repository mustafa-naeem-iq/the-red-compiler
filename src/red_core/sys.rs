#[cfg(target_os = "macos")]
pub mod os {
    use core::ffi::c_void;
    use core::ptr;

    pub const PROT_READ: i32 = 0x01;
    pub const PROT_WRITE: i32 = 0x02;
    pub const PROT_EXEC: i32 = 0x04;
    pub const MAP_PRIVATE: i32 = 0x0002;
    pub const MAP_JIT: i32 = 0x0800;
    pub const MAP_ANON: i32 = 0x1000;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

    pub const EVFILT_READ: i16 = -1;
    pub const EVFILT_WRITE: i16 = -2;
    pub const EV_ADD: u16 = 0x0001;
    pub const EV_DELETE: u16 = 0x0002;
    pub const EV_ENABLE: u16 = 0x0004;
    #[allow(dead_code)]
    pub const EV_ONESHOT: u16 = 0x0010;
    #[allow(dead_code)]
    pub const EV_CLEAR: u16 = 0x0020;
    #[allow(dead_code)]
    pub const EV_EOF: u16 = 0x8000;
    pub const EV_ERROR: u16 = 0x4000;

    pub const F_GETFL: i32 = 3;
    pub const F_SETFL: i32 = 4;
    pub const O_NONBLOCK: i32 = 0x0004;

    pub const POLLIN: i16 = 0x0001;
    pub const POLLOUT: i16 = 0x0004;
    #[allow(dead_code)]
    pub const POLLERR: i16 = 0x0008;
    #[allow(dead_code)]
    pub const POLLHUP: i16 = 0x0010;
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;
    pub const CLOCK_MONOTONIC: i32 = 6;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct PollFd {
        pub fd: i32,
        pub events: i16,
        pub revents: i16,
    }

    pub const RTLD_LAZY: i32 = 1;
    #[allow(dead_code)]
    pub const RTLD_LOCAL: i32 = 4;
    pub const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct KEvent {
        pub ident: usize,
        pub filter: i16,
        pub flags: u16,
        pub fflags: u32,
        pub data: isize,
        pub udata: *mut c_void,
    }

    impl Default for KEvent {
        fn default() -> Self {
            Self {
                ident: 0,
                filter: 0,
                flags: 0,
                fflags: 0,
                data: 0,
                udata: ptr::null_mut(),
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Timespec {
        pub tv_sec: isize,
        pub tv_nsec: isize,
    }

    extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
        pub fn sys_icache_invalidate(start: *mut c_void, len: usize);
        #[cfg(target_arch = "aarch64")]
        pub fn pthread_jit_write_protect_np(enabled: i32);

        pub fn kqueue() -> i32;
        pub fn kevent(
            kq: i32,
            changelist: *const KEvent,
            nchanges: i32,
            eventlist: *mut KEvent,
            nevents: i32,
            timeout: *const Timespec,
        ) -> i32;
        pub fn pipe(fds: *mut i32) -> i32;
        pub fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
        pub fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
        pub fn close(fd: i32) -> i32;
        pub fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        pub fn dlopen(filename: *const core::ffi::c_char, flags: i32) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const core::ffi::c_char) -> *mut c_void;
        pub fn dlerror() -> *const core::ffi::c_char;
        pub fn dlclose(handle: *mut c_void) -> i32;
        pub fn poll(fds: *mut PollFd, nfds: core::ffi::c_uint, timeout: i32) -> i32;
        pub fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        pub fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
        pub fn isatty(fd: i32) -> i32;
    }
}

#[cfg(target_os = "linux")]
pub mod os {
    use core::ffi::c_void;

    pub const PROT_READ: i32 = 0x01;
    pub const PROT_WRITE: i32 = 0x02;
    pub const PROT_EXEC: i32 = 0x04;
    pub const MAP_PRIVATE: i32 = 0x02;
    pub const MAP_ANON: i32 = 0x20;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

    pub const EPOLLIN: u32 = 0x001;
    pub const EPOLLOUT: u32 = 0x004;
    #[allow(dead_code)]
    pub const EPOLLERR: u32 = 0x008;
    pub const EPOLLHUP: u32 = 0x010;
    pub const EPOLLRDHUP: u32 = 0x2000;
    pub const EPOLL_CTL_ADD: i32 = 1;
    pub const EPOLL_CTL_DEL: i32 = 2;
    pub const EPOLL_CTL_MOD: i32 = 3;
    pub const EPOLL_CLOEXEC: i32 = 0x80000;

    pub const F_GETFL: i32 = 3;
    pub const F_SETFL: i32 = 4;
    pub const O_NONBLOCK: i32 = 0x0800;

    pub const POLLIN: i16 = 0x0001;
    pub const POLLOUT: i16 = 0x0004;
    #[allow(dead_code)]
    pub const POLLERR: i16 = 0x0008;
    #[allow(dead_code)]
    pub const POLLHUP: i16 = 0x0010;
    pub const SIGINT: i32 = 2;
    pub const SIGTERM: i32 = 15;
    pub const CLOCK_MONOTONIC: i32 = 1;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Timespec {
        pub tv_sec: isize,
        pub tv_nsec: isize,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct PollFd {
        pub fd: i32,
        pub events: i16,
        pub revents: i16,
    }

    pub const RTLD_LAZY: i32 = 1;
    #[allow(dead_code)]
    pub const RTLD_LOCAL: i32 = 0;
    pub const RTLD_DEFAULT: *mut c_void = core::ptr::null_mut();

    #[repr(C)]
    #[cfg_attr(target_arch = "x86_64", repr(packed))]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct EpollEvent {
        pub events: u32,
        pub data: u64,
    }

    extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
        pub fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        pub fn __clear_cache(begin: *mut c_void, end: *mut c_void);

        pub fn epoll_create1(flags: i32) -> i32;
        pub fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut EpollEvent) -> i32;
        pub fn epoll_wait(epfd: i32, events: *mut EpollEvent, maxevents: i32, timeout: i32) -> i32;
        pub fn pipe(fds: *mut i32) -> i32;
        pub fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
        pub fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
        pub fn close(fd: i32) -> i32;
        pub fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        pub fn dlopen(filename: *const core::ffi::c_char, flags: i32) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const core::ffi::c_char) -> *mut c_void;
        pub fn dlerror() -> *const core::ffi::c_char;
        pub fn dlclose(handle: *mut c_void) -> i32;
        pub fn poll(fds: *mut PollFd, nfds: core::ffi::c_ulong, timeout: i32) -> i32;
        pub fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        pub fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
        pub fn isatty(fd: i32) -> i32;
    }
}

static mut SHUTDOWN_FLAG_PTR: Option<&'static std::sync::atomic::AtomicBool> = None;

extern "C" fn handle_shutdown_signal(_sig: i32) {
    #[allow(static_mut_refs)]
    unsafe {
        if let Some(flag) = SHUTDOWN_FLAG_PTR {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Registers `SIGINT` and `SIGTERM` handlers that flip `flag` atomically to `true`.
pub fn install_shutdown_signal_flag(flag: &'static std::sync::atomic::AtomicBool) {
    unsafe {
        SHUTDOWN_FLAG_PTR = Some(flag);
        os::signal(os::SIGINT, handle_shutdown_signal);
        os::signal(os::SIGTERM, handle_shutdown_signal);
    }
}
