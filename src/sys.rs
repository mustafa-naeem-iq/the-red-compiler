#[cfg(target_os = "macos")]
pub mod os {
    use core::ffi::c_void;

    pub const PROT_READ: i32 = 0x01;
    pub const PROT_WRITE: i32 = 0x02;
    pub const PROT_EXEC: i32 = 0x04;
    pub const MAP_PRIVATE: i32 = 0x0002;
    pub const MAP_JIT: i32 = 0x0800;
    pub const MAP_ANON: i32 = 0x1000;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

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
    }
}
