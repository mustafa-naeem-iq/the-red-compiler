use std::io::{self, ErrorKind};
use std::ptr;

use crate::sys::os;

const PAGE_ALIGN: usize = 16 * 1024;

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// `W^X`-compliant executable machine-code arena.
pub struct ExecArena {
    base: *mut u8,
    capacity: usize,
    cursor: usize,
}

unsafe impl Send for ExecArena {}

impl ExecArena {
    pub fn new(capacity: usize) -> io::Result<Self> {
        let cap = align_up(capacity.max(PAGE_ALIGN), PAGE_ALIGN);

        #[cfg(target_os = "macos")]
        let ptr = unsafe {
            os::mmap(
                ptr::null_mut(),
                cap,
                os::PROT_READ | os::PROT_WRITE | os::PROT_EXEC,
                os::MAP_PRIVATE | os::MAP_ANON | os::MAP_JIT,
                -1,
                0,
            )
        };

        #[cfg(target_os = "linux")]
        let ptr = unsafe {
            os::mmap(
                ptr::null_mut(),
                cap,
                os::PROT_READ | os::PROT_EXEC,
                os::MAP_PRIVATE | os::MAP_ANON,
                -1,
                0,
            )
        };

        if ptr == os::MAP_FAILED || ptr.is_null() {
            return Err(io::Error::last_os_error());
        }

        Ok(Self {
            base: ptr.cast::<u8>(),
            capacity: cap,
            cursor: 0,
        })
    }

    /// Copies position-independent machine code into executable memory with 16-byte alignment
    /// and flushes the instruction cache before returning the callable address.
    pub fn write_code(&mut self, code: &[u8]) -> io::Result<usize> {
        if code.is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "cannot write empty machine code blob",
            ));
        }
        let start = align_up(self.cursor, 16);
        let end = start
            .checked_add(code.len())
            .ok_or_else(|| io::Error::new(ErrorKind::OutOfMemory, "arena overflow"))?;
        if end > self.capacity {
            return Err(io::Error::new(
                ErrorKind::OutOfMemory,
                "ExecArena capacity exhausted",
            ));
        }

        let dst = unsafe { self.base.add(start) };

        #[cfg(target_os = "macos")]
        unsafe {
            #[cfg(target_arch = "aarch64")]
            os::pthread_jit_write_protect_np(0);
            ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
            #[cfg(target_arch = "aarch64")]
            os::pthread_jit_write_protect_np(1);
            os::sys_icache_invalidate(dst.cast(), code.len());
        }

        #[cfg(target_os = "linux")]
        unsafe {
            let page_start = start & !(PAGE_ALIGN - 1);
            let page_end = align_up(end, PAGE_ALIGN);
            let span = page_end - page_start;
            let page_ptr = self.base.add(page_start).cast();
            if os::mprotect(page_ptr, span, os::PROT_READ | os::PROT_WRITE) != 0 {
                return Err(io::Error::last_os_error());
            }
            ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
            os::__clear_cache(dst.cast(), dst.add(code.len()).cast());
            if os::mprotect(page_ptr, span, os::PROT_READ | os::PROT_EXEC) != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        self.cursor = end;
        Ok(dst as usize)
    }

    pub fn used(&self) -> usize {
        self.cursor
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

impl Drop for ExecArena {
    fn drop(&mut self) {
        if !self.base.is_null() {
            unsafe {
                let _ = os::munmap(self.base.cast(), self.capacity);
            }
            self.base = ptr::null_mut();
        }
    }
}
