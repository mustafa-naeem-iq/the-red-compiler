use core::ffi::c_void;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::actor::{ActorId, ActorSystemInner};
use crate::hash::SlotId;
use crate::sys::os;
use crate::tls::{TlsConn, TlsHandshakeState, TlsIoResult, TlsServerCtx};
use crate::value::{DetachedValue, RedValue, RED_NIL};

/// Unique handle for an async TCP listener or connection managed by `IoReactor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SocketId(pub u64);

/// Runtime counters for async timers and `kqueue`/`epoll` TCP I/O.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoMetrics {
    pub timers_scheduled: u64,
    pub timers_fired: u64,
    pub tcp_accepts: u64,
    pub tcp_bytes_read: u64,
    pub tcp_bytes_written: u64,
    pub active_listeners: u64,
    pub active_conns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcceptMode {
    SpawnPerConn { handler_slot: SlotId },
    NotifyOwner { owner_pid: ActorId },
}

#[derive(Clone, Debug, PartialEq)]
enum TimerAction {
    Deliver {
        from: ActorId,
        to: ActorId,
        payload: DetachedValue,
    },
    ReceiveTimeout {
        pid: ActorId,
        wait_seq: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct TimerEntry {
    deadline: Instant,
    seq: u64,
    action: TimerAction,
}

impl Eq for TimerEntry {}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FdKind {
    Wake,
    Listener(SocketId),
    Conn(SocketId),
}

struct ListenerEntry {
    listener: TcpListener,
    fd: RawFd,
    local_addr: SocketAddr,
    mode: AcceptMode,
    tls_ctx: Option<Arc<TlsServerCtx>>,
}

struct ConnEntry {
    // Drop TLS before closing `stream` so `SSL_shutdown` can emit `close_notify`.
    tls: Option<TlsConn>,
    stream: TcpStream,
    fd: RawFd,
    local_addr: Option<SocketAddr>,
    owner_pid: ActorId,
    write_buf: VecDeque<u8>,
    write_armed: bool,
    close_after_write: bool,
}

struct ReactorState {
    timers: BinaryHeap<Reverse<TimerEntry>>,
    listeners: HashMap<SocketId, ListenerEntry>,
    conns: HashMap<SocketId, ConnEntry>,
    fd_map: HashMap<RawFd, FdKind>,
}

struct AtomicIoMetrics {
    timers_scheduled: AtomicU64,
    timers_fired: AtomicU64,
    tcp_accepts: AtomicU64,
    tcp_bytes_read: AtomicU64,
    tcp_bytes_written: AtomicU64,
}

impl AtomicIoMetrics {
    fn new() -> Self {
        Self {
            timers_scheduled: AtomicU64::new(0),
            timers_fired: AtomicU64::new(0),
            tcp_accepts: AtomicU64::new(0),
            tcp_bytes_read: AtomicU64::new(0),
            tcp_bytes_written: AtomicU64::new(0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ReadyEvent {
    fd: RawFd,
    readable: bool,
    writable: bool,
}

pub(crate) struct IoReactor {
    poller_fd: RawFd,
    wake_read_fd: RawFd,
    wake_write_fd: RawFd,
    next_sock_id: AtomicU64,
    next_timer_seq: AtomicU64,
    state: Mutex<ReactorState>,
    metrics: AtomicIoMetrics,
}

unsafe fn set_nonblocking_fd(fd: RawFd) -> io::Result<()> {
    let flags = os::fcntl(fd, os::F_GETFL);
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if os::fcntl(fd, os::F_SETFL, flags | os::O_NONBLOCK) < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod poller {
    use super::*;

    pub fn create_poller() -> io::Result<RawFd> {
        let fd = unsafe { os::kqueue() };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    }

    pub fn register_read(poller_fd: RawFd, fd: RawFd) -> io::Result<()> {
        let ev = os::KEvent {
            ident: fd as usize,
            filter: os::EVFILT_READ,
            flags: os::EV_ADD | os::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        let rc = unsafe {
            os::kevent(
                poller_fd,
                &ev,
                1,
                core::ptr::null_mut(),
                0,
                core::ptr::null(),
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn set_write(poller_fd: RawFd, fd: RawFd, enabled: bool) -> io::Result<()> {
        let flags = if enabled {
            os::EV_ADD | os::EV_ENABLE
        } else {
            os::EV_DELETE
        };
        let ev = os::KEvent {
            ident: fd as usize,
            filter: os::EVFILT_WRITE,
            flags,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        let rc = unsafe {
            os::kevent(
                poller_fd,
                &ev,
                1,
                core::ptr::null_mut(),
                0,
                core::ptr::null(),
            )
        };
        if rc < 0 && enabled {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn deregister(poller_fd: RawFd, fd: RawFd, write_armed: bool) {
        let ev_r = os::KEvent {
            ident: fd as usize,
            filter: os::EVFILT_READ,
            flags: os::EV_DELETE,
            fflags: 0,
            data: 0,
            udata: core::ptr::null_mut(),
        };
        unsafe {
            let _ = os::kevent(
                poller_fd,
                &ev_r,
                1,
                core::ptr::null_mut(),
                0,
                core::ptr::null(),
            );
        }
        if write_armed {
            let _ = set_write(poller_fd, fd, false);
        }
    }

    pub fn poll(
        poller_fd: RawFd,
        timeout: Option<Duration>,
        out: &mut Vec<ReadyEvent>,
    ) -> io::Result<()> {
        out.clear();
        let mut raw = [os::KEvent::default(); 64];
        let ts = timeout.map(|d| os::Timespec {
            tv_sec: d.as_secs() as isize,
            tv_nsec: d.subsec_nanos() as isize,
        });
        let ts_ptr = match &ts {
            Some(t) => t as *const os::Timespec,
            None => core::ptr::null(),
        };

        let n = loop {
            let rc = unsafe {
                os::kevent(
                    poller_fd,
                    core::ptr::null(),
                    0,
                    raw.as_mut_ptr(),
                    raw.len() as i32,
                    ts_ptr,
                )
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            break rc as usize;
        };

        for ev in &raw[..n] {
            if (ev.flags & os::EV_ERROR) != 0 {
                continue;
            }
            let fd = ev.ident as RawFd;
            let readable = ev.filter == os::EVFILT_READ;
            let writable = ev.filter == os::EVFILT_WRITE;
            if let Some(prev) = out.iter_mut().find(|e| e.fd == fd) {
                prev.readable |= readable;
                prev.writable |= writable;
            } else {
                out.push(ReadyEvent {
                    fd,
                    readable,
                    writable,
                });
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod poller {
    use super::*;

    pub fn create_poller() -> io::Result<RawFd> {
        let fd = unsafe { os::epoll_create1(os::EPOLL_CLOEXEC) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    }

    pub fn register_read(poller_fd: RawFd, fd: RawFd) -> io::Result<()> {
        let mut ev = os::EpollEvent {
            events: os::EPOLLIN | os::EPOLLRDHUP,
            data: fd as u64,
        };
        let rc = unsafe { os::epoll_ctl(poller_fd, os::EPOLL_CTL_ADD, fd, &mut ev) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn set_write(poller_fd: RawFd, fd: RawFd, enabled: bool) -> io::Result<()> {
        let mut ev = os::EpollEvent {
            events: if enabled {
                os::EPOLLIN | os::EPOLLOUT | os::EPOLLRDHUP
            } else {
                os::EPOLLIN | os::EPOLLRDHUP
            },
            data: fd as u64,
        };
        let rc = unsafe { os::epoll_ctl(poller_fd, os::EPOLL_CTL_MOD, fd, &mut ev) };
        if rc < 0 && enabled {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn deregister(poller_fd: RawFd, fd: RawFd, _write_armed: bool) {
        unsafe {
            let _ = os::epoll_ctl(poller_fd, os::EPOLL_CTL_DEL, fd, core::ptr::null_mut());
        }
    }

    pub fn poll(
        poller_fd: RawFd,
        timeout: Option<Duration>,
        out: &mut Vec<ReadyEvent>,
    ) -> io::Result<()> {
        out.clear();
        let mut raw = [os::EpollEvent::default(); 64];
        let timeout_ms = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(i32::MAX as u128) as i32,
        };

        let n = loop {
            let rc = unsafe {
                os::epoll_wait(poller_fd, raw.as_mut_ptr(), raw.len() as i32, timeout_ms)
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            break rc as usize;
        };

        for ev in &raw[..n] {
            let fd = ev.data as RawFd;
            let mask = ev.events;
            let readable =
                (mask & (os::EPOLLIN | os::EPOLLHUP | os::EPOLLERR | os::EPOLLRDHUP)) != 0;
            let writable = (mask & os::EPOLLOUT) != 0;
            out.push(ReadyEvent {
                fd,
                readable,
                writable,
            });
        }
        Ok(())
    }
}

impl IoReactor {
    pub fn new() -> io::Result<Self> {
        let poller_fd = poller::create_poller()?;
        let mut fds = [0i32; 2];
        if unsafe { os::pipe(fds.as_mut_ptr()) } < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                os::close(poller_fd);
            }
            return Err(err);
        }
        let wake_read_fd = fds[0];
        let wake_write_fd = fds[1];
        if let Err(err) = (|| unsafe {
            set_nonblocking_fd(wake_read_fd)?;
            set_nonblocking_fd(wake_write_fd)?;
            poller::register_read(poller_fd, wake_read_fd)
        })() {
            unsafe {
                os::close(poller_fd);
                os::close(wake_read_fd);
                os::close(wake_write_fd);
            }
            return Err(err);
        }

        let mut fd_map = HashMap::new();
        fd_map.insert(wake_read_fd, FdKind::Wake);

        Ok(Self {
            poller_fd,
            wake_read_fd,
            wake_write_fd,
            next_sock_id: AtomicU64::new(1),
            next_timer_seq: AtomicU64::new(1),
            state: Mutex::new(ReactorState {
                timers: BinaryHeap::new(),
                listeners: HashMap::new(),
                conns: HashMap::new(),
                fd_map,
            }),
            metrics: AtomicIoMetrics::new(),
        })
    }

    pub fn wake(&self) {
        let byte: u8 = 1;
        unsafe {
            let _ = os::write(self.wake_write_fd, (&byte as *const u8) as *const c_void, 1);
        }
    }

    fn drain_wake_pipe(&self) {
        let mut buf = [0u8; 64];
        loop {
            let rc = unsafe {
                os::read(
                    self.wake_read_fd,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len(),
                )
            };
            if rc <= 0 {
                break;
            }
        }
    }

    fn push_timer(&self, deadline: Instant, action: TimerAction) {
        let seq = self.next_timer_seq.fetch_add(1, Ordering::Relaxed);
        let should_wake = {
            let mut st = self.state.lock().unwrap();
            let prev_earliest = st.timers.peek().map(|Reverse(t)| t.deadline);
            st.timers.push(Reverse(TimerEntry {
                deadline,
                seq,
                action,
            }));
            prev_earliest.map_or(true, |earliest| deadline < earliest)
        };
        self.metrics
            .timers_scheduled
            .fetch_add(1, Ordering::Relaxed);
        if should_wake {
            self.wake();
        }
    }

    pub fn schedule_timer(
        &self,
        from: ActorId,
        to: ActorId,
        delay: Duration,
        payload: DetachedValue,
    ) {
        self.push_timer(
            Instant::now() + delay,
            TimerAction::Deliver { from, to, payload },
        );
    }

    pub fn schedule_receive_timeout(&self, pid: ActorId, wait_seq: u64, delay: Duration) {
        self.push_timer(
            Instant::now() + delay,
            TimerAction::ReceiveTimeout { pid, wait_seq },
        );
    }

    pub fn tcp_listen(&self, addr: &str, mode: AcceptMode) -> io::Result<(SocketId, SocketAddr)> {
        self.listen_inner(addr, mode, None)
    }

    pub fn tls_listen(
        &self,
        addr: &str,
        cert_path: &str,
        key_path: &str,
        mode: AcceptMode,
    ) -> io::Result<(SocketId, SocketAddr)> {
        let ctx = Arc::new(TlsServerCtx::from_pem_files(cert_path, key_path)?);
        self.listen_inner(addr, mode, Some(ctx))
    }

    fn listen_inner(
        &self,
        addr: &str,
        mode: AcceptMode,
        tls_ctx: Option<Arc<TlsServerCtx>>,
    ) -> io::Result<(SocketId, SocketAddr)> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let fd = listener.as_raw_fd();
        let sock_id = SocketId(self.next_sock_id.fetch_add(1, Ordering::Relaxed));

        poller::register_read(self.poller_fd, fd)?;
        {
            let mut st = self.state.lock().unwrap();
            st.fd_map.insert(fd, FdKind::Listener(sock_id));
            st.listeners.insert(
                sock_id,
                ListenerEntry {
                    listener,
                    fd,
                    local_addr,
                    mode,
                    tls_ctx,
                },
            );
        }
        self.wake();
        Ok((sock_id, local_addr))
    }

    pub fn close_all_listeners(&self) {
        {
            let mut st = self.state.lock().unwrap();
            let all: Vec<ListenerEntry> = st.listeners.drain().map(|(_, v)| v).collect();
            for l in all {
                st.fd_map.remove(&l.fd);
                poller::deregister(self.poller_fd, l.fd, false);
            }
        }
        self.wake();
    }

    pub fn tcp_connect(&self, addr: &str, owner_pid: ActorId) -> io::Result<SocketId> {
        let stream = TcpStream::connect(addr)?;
        stream.set_nonblocking(true)?;
        let local_addr = stream.local_addr().ok();
        let fd = stream.as_raw_fd();
        let sock_id = SocketId(self.next_sock_id.fetch_add(1, Ordering::Relaxed));

        poller::register_read(self.poller_fd, fd)?;
        {
            let mut st = self.state.lock().unwrap();
            st.fd_map.insert(fd, FdKind::Conn(sock_id));
            st.conns.insert(
                sock_id,
                ConnEntry {
                    stream,
                    fd,
                    local_addr,
                    owner_pid,
                    write_buf: VecDeque::new(),
                    write_armed: false,
                    close_after_write: false,
                    tls: None,
                },
            );
        }
        self.wake();
        Ok(sock_id)
    }

    pub fn tcp_local_addr(&self, sock_id: SocketId) -> Option<SocketAddr> {
        let st = self.state.lock().unwrap();
        if let Some(l) = st.listeners.get(&sock_id) {
            return Some(l.local_addr);
        }
        st.conns.get(&sock_id).and_then(|c| c.local_addr)
    }

    pub fn tcp_write(&self, sock_id: SocketId, bytes: &[u8]) -> io::Result<usize> {
        let mut need_wake = false;
        let res = {
            let mut st = self.state.lock().unwrap();
            let Some(conn) = st.conns.get_mut(&sock_id) else {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "socket not found or closed",
                ));
            };
            if bytes.is_empty() {
                return Ok(0);
            }

            let mut written = 0usize;
            let mut fatal_err: Option<io::Error> = None;
            let tls_ready = conn.tls.as_ref().map_or(true, |t| t.is_handshake_done());
            if conn.write_buf.is_empty() && tls_ready {
                if let Some(tls) = conn.tls.as_mut() {
                    while written < bytes.len() {
                        match tls.write(&bytes[written..]) {
                            TlsIoResult::Ok(n) => {
                                written += n;
                                self.metrics
                                    .tcp_bytes_written
                                    .fetch_add(n as u64, Ordering::Relaxed);
                            }
                            TlsIoResult::WantRead | TlsIoResult::WantWrite => break,
                            TlsIoResult::Eof | TlsIoResult::Error => {
                                fatal_err = Some(io::Error::new(
                                    io::ErrorKind::BrokenPipe,
                                    "tls write failed",
                                ));
                                break;
                            }
                        }
                    }
                } else {
                    while written < bytes.len() {
                        match conn.stream.write(&bytes[written..]) {
                            Ok(0) => {
                                fatal_err = Some(io::Error::new(
                                    io::ErrorKind::WriteZero,
                                    "tcp write returned 0",
                                ));
                                break;
                            }
                            Ok(n) => {
                                written += n;
                                self.metrics
                                    .tcp_bytes_written
                                    .fetch_add(n as u64, Ordering::Relaxed);
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(e) => {
                                fatal_err = Some(e);
                                break;
                            }
                        }
                    }
                }
            }

            if let Some(err) = fatal_err {
                let fd = conn.fd;
                let write_armed = conn.write_armed;
                st.conns.remove(&sock_id);
                st.fd_map.remove(&fd);
                poller::deregister(self.poller_fd, fd, write_armed);
                return Err(err);
            }

            if written < bytes.len() {
                const MAX_CONN_WRITE_BUF: usize = 4 * 1024 * 1024;
                let rem = bytes.len() - written;
                if conn.write_buf.len().saturating_add(rem) > MAX_CONN_WRITE_BUF {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "connection write buffer full (backpressure limit exceeded)",
                    ));
                }
                conn.write_buf.extend(&bytes[written..]);
                if !conn.write_armed {
                    poller::set_write(self.poller_fd, conn.fd, true)?;
                    conn.write_armed = true;
                    need_wake = true;
                }
            }
            Ok(bytes.len())
        };

        if need_wake {
            self.wake();
        }
        res
    }

    pub fn tcp_close(&self, sock_id: SocketId) -> bool {
        let removed = {
            let mut st = self.state.lock().unwrap();
            if let Some(entry) = st.listeners.remove(&sock_id) {
                st.fd_map.remove(&entry.fd);
                poller::deregister(self.poller_fd, entry.fd, false);
                drop(entry);
                return true;
            }
            if let Some(conn) = st.conns.get_mut(&sock_id) {
                if !conn.write_buf.is_empty() {
                    conn.close_after_write = true;
                    return true;
                }
            }
            if let Some(conn) = st.conns.remove(&sock_id) {
                st.fd_map.remove(&conn.fd);
                poller::deregister(self.poller_fd, conn.fd, conn.write_armed);
                drop(conn);
                true
            } else {
                false
            }
        };
        removed
    }

    pub fn close_for_owner(&self, pid: ActorId) {
        let mut st = self.state.lock().unwrap();
        let dead_conns: Vec<SocketId> = st
            .conns
            .iter()
            .filter_map(|(&id, c)| if c.owner_pid == pid { Some(id) } else { None })
            .collect();
        for cid in dead_conns {
            if let Some(conn) = st.conns.remove(&cid) {
                st.fd_map.remove(&conn.fd);
                poller::deregister(self.poller_fd, conn.fd, conn.write_armed);
            }
        }
        let dead_listeners: Vec<SocketId> = st
            .listeners
            .iter()
            .filter_map(|(&id, l)| match l.mode {
                AcceptMode::NotifyOwner { owner_pid } if owner_pid == pid => Some(id),
                _ => None,
            })
            .collect();
        for lid in dead_listeners {
            if let Some(l) = st.listeners.remove(&lid) {
                st.fd_map.remove(&l.fd);
                poller::deregister(self.poller_fd, l.fd, false);
            }
        }
    }

    pub fn metrics(&self) -> IoMetrics {
        let st = self.state.lock().unwrap();
        IoMetrics {
            timers_scheduled: self.metrics.timers_scheduled.load(Ordering::Relaxed),
            timers_fired: self.metrics.timers_fired.load(Ordering::Relaxed),
            tcp_accepts: self.metrics.tcp_accepts.load(Ordering::Relaxed),
            tcp_bytes_read: self.metrics.tcp_bytes_read.load(Ordering::Relaxed),
            tcp_bytes_written: self.metrics.tcp_bytes_written.load(Ordering::Relaxed),
            active_listeners: st.listeners.len() as u64,
            active_conns: st.conns.len() as u64,
        }
    }

    pub(crate) fn run_loop(&self, system: &ActorSystemInner) {
        let mut events = Vec::with_capacity(64);
        let mut read_buf = [0u8; 8192];

        while !system.is_shutdown() {
            self.fire_due_timers(system);

            let timeout = {
                let st = self.state.lock().unwrap();
                st.timers
                    .peek()
                    .map(|Reverse(t)| t.deadline.saturating_duration_since(Instant::now()))
            };

            if poller::poll(self.poller_fd, timeout, &mut events).is_err() {
                break;
            }
            if system.is_shutdown() {
                break;
            }

            self.fire_due_timers(system);

            for ev in &events {
                let kind = { self.state.lock().unwrap().fd_map.get(&ev.fd).copied() };
                let Some(kind) = kind else {
                    continue;
                };
                match kind {
                    FdKind::Wake => self.drain_wake_pipe(),
                    FdKind::Listener(lid) => {
                        if ev.readable {
                            self.handle_listener_ready(lid, system);
                        }
                    }
                    FdKind::Conn(cid) => {
                        self.handle_conn_ready(
                            cid,
                            ev.readable,
                            ev.writable,
                            &mut read_buf,
                            system,
                        );
                    }
                }
            }
        }
    }

    fn fire_due_timers(&self, system: &ActorSystemInner) {
        let due: Vec<TimerEntry> = {
            let now = Instant::now();
            let mut st = self.state.lock().unwrap();
            let mut out = Vec::new();
            while let Some(Reverse(top)) = st.timers.peek() {
                if top.deadline <= now {
                    out.push(st.timers.pop().unwrap().0);
                } else {
                    break;
                }
            }
            out
        };
        for t in due {
            match t.action {
                TimerAction::Deliver { from, to, payload } => {
                    let _ = system.send_detached(from, to, payload);
                }
                TimerAction::ReceiveTimeout { pid, wait_seq } => {
                    system.deliver_receive_timeout(pid, wait_seq);
                }
            }
            self.metrics.timers_fired.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn handle_listener_ready(&self, lid: SocketId, system: &ActorSystemInner) {
        let mut accepted = Vec::new();
        {
            let st = self.state.lock().unwrap();
            let Some(entry) = st.listeners.get(&lid) else {
                return;
            };
            loop {
                match entry.listener.accept() {
                    Ok((stream, _peer)) => {
                        accepted.push((stream, entry.mode, entry.tls_ctx.clone()))
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        for (stream, mode, tls_ctx) in accepted {
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let local_addr = stream.local_addr().ok();
            let fd = stream.as_raw_fd();
            let tls_conn = match tls_ctx {
                Some(ref ctx) => match TlsConn::new_server(ctx, fd) {
                    Ok(t) => Some(t),
                    Err(_) => continue,
                },
                None => None,
            };
            let sock_id = SocketId(self.next_sock_id.fetch_add(1, Ordering::Relaxed));
            let owner_pid = match mode {
                AcceptMode::SpawnPerConn { handler_slot } => {
                    system.spawn(handler_slot, RedValue::from_int(sock_id.0 as i64).0)
                }
                AcceptMode::NotifyOwner { owner_pid } => owner_pid,
            };

            let registered = {
                let mut st = self.state.lock().unwrap();
                if poller::register_read(self.poller_fd, fd).is_ok() {
                    st.fd_map.insert(fd, FdKind::Conn(sock_id));
                    st.conns.insert(
                        sock_id,
                        ConnEntry {
                            stream,
                            fd,
                            local_addr,
                            owner_pid,
                            write_buf: VecDeque::new(),
                            write_armed: false,
                            close_after_write: false,
                            tls: tls_conn,
                        },
                    );
                    true
                } else {
                    false
                }
            };

            if registered {
                self.metrics.tcp_accepts.fetch_add(1, Ordering::Relaxed);
                if let AcceptMode::NotifyOwner { owner_pid } = mode {
                    if !system.send(
                        ActorId(sock_id.0),
                        owner_pid,
                        RedValue::from_int(sock_id.0 as i64).0,
                    ) {
                        let _ = self.tcp_close(sock_id);
                    }
                }
            }
        }
    }

    fn handle_conn_ready(
        &self,
        cid: SocketId,
        readable: bool,
        writable: bool,
        read_buf: &mut [u8],
        system: &ActorSystemInner,
    ) {
        let mut chunks: Vec<Arc<[u8]>> = Vec::new();
        let mut eof_closed = false;
        let owner_pid: ActorId;

        let mut tls_handshake_failed = false;

        {
            let mut st = self.state.lock().unwrap();
            let mut failed_fd: Option<(i32, bool)> = None;
            {
                let Some(conn) = st.conns.get_mut(&cid) else {
                    return;
                };
                owner_pid = conn.owner_pid;

                if let Some(tls) = conn.tls.as_mut() {
                    if !tls.is_handshake_done() {
                        match tls.drive_handshake() {
                            TlsHandshakeState::Done => {}
                            TlsHandshakeState::WantWrite => {
                                if !conn.write_armed {
                                    let _ = poller::set_write(self.poller_fd, conn.fd, true);
                                    conn.write_armed = true;
                                }
                                return;
                            }
                            TlsHandshakeState::WantRead => {
                                if conn.write_armed && conn.write_buf.is_empty() {
                                    let _ = poller::set_write(self.poller_fd, conn.fd, false);
                                    conn.write_armed = false;
                                }
                                return;
                            }
                            TlsHandshakeState::Error => {
                                failed_fd = Some((conn.fd, conn.write_armed));
                            }
                        }
                    }
                }
            }

            if let Some((fd, armed)) = failed_fd {
                st.conns.remove(&cid);
                st.fd_map.remove(&fd);
                poller::deregister(self.poller_fd, fd, armed);
                tls_handshake_failed = true;
            }

            if tls_handshake_failed {
                drop(st);
                let _ =
                    system.send_detached(ActorId(cid.0), owner_pid, DetachedValue::Imm(RED_NIL));
                return;
            }

            let Some(conn) = st.conns.get_mut(&cid) else {
                return;
            };

            if writable || (conn.tls.is_some() && !conn.write_buf.is_empty()) {
                let mut write_failed = false;
                let mut want_write_again = false;
                while !conn.write_buf.is_empty() {
                    let front = conn.write_buf.as_slices().0;
                    if front.is_empty() {
                        break;
                    }
                    if let Some(tls) = conn.tls.as_mut() {
                        match tls.write(front) {
                            TlsIoResult::Ok(n) => {
                                conn.write_buf.drain(..n);
                                self.metrics
                                    .tcp_bytes_written
                                    .fetch_add(n as u64, Ordering::Relaxed);
                            }
                            TlsIoResult::WantWrite => {
                                want_write_again = true;
                                break;
                            }
                            TlsIoResult::WantRead => break,
                            TlsIoResult::Eof | TlsIoResult::Error => {
                                write_failed = true;
                                break;
                            }
                        }
                    } else {
                        match conn.stream.write(front) {
                            Ok(0) => {
                                write_failed = true;
                                break;
                            }
                            Ok(n) => {
                                conn.write_buf.drain(..n);
                                self.metrics
                                    .tcp_bytes_written
                                    .fetch_add(n as u64, Ordering::Relaxed);
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                want_write_again = true;
                                break;
                            }
                            Err(_) => {
                                write_failed = true;
                                break;
                            }
                        }
                    }
                }

                if write_failed || (conn.write_buf.is_empty() && conn.close_after_write) {
                    let fd = conn.fd;
                    let armed = conn.write_armed;
                    st.conns.remove(&cid);
                    st.fd_map.remove(&fd);
                    poller::deregister(self.poller_fd, fd, armed);
                    return;
                }
                if !conn.write_buf.is_empty() && want_write_again && !conn.write_armed {
                    let _ = poller::set_write(self.poller_fd, conn.fd, true);
                    conn.write_armed = true;
                } else if conn.write_buf.is_empty() && conn.write_armed {
                    let _ = poller::set_write(self.poller_fd, conn.fd, false);
                    conn.write_armed = false;
                }
            }

            if readable {
                if let Some(tls) = conn.tls.as_mut() {
                    loop {
                        match tls.read(read_buf) {
                            TlsIoResult::Ok(n) => {
                                self.metrics
                                    .tcp_bytes_read
                                    .fetch_add(n as u64, Ordering::Relaxed);
                                chunks.push(Arc::<[u8]>::from(&read_buf[..n]));
                            }
                            TlsIoResult::WantRead => break,
                            TlsIoResult::WantWrite => {
                                if !conn.write_armed {
                                    let _ = poller::set_write(self.poller_fd, conn.fd, true);
                                    conn.write_armed = true;
                                }
                                break;
                            }
                            TlsIoResult::Eof | TlsIoResult::Error => {
                                eof_closed = true;
                                break;
                            }
                        }
                    }
                } else {
                    loop {
                        match conn.stream.read(read_buf) {
                            Ok(0) => {
                                eof_closed = true;
                                break;
                            }
                            Ok(n) => {
                                self.metrics
                                    .tcp_bytes_read
                                    .fetch_add(n as u64, Ordering::Relaxed);
                                chunks.push(Arc::<[u8]>::from(&read_buf[..n]));
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                eof_closed = true;
                                break;
                            }
                        }
                    }
                }

                if eof_closed {
                    let fd = conn.fd;
                    let armed = conn.write_armed;
                    st.conns.remove(&cid);
                    st.fd_map.remove(&fd);
                    poller::deregister(self.poller_fd, fd, armed);
                }
            }
        }

        for chunk in chunks {
            if !system.send_detached(ActorId(cid.0), owner_pid, DetachedValue::FrozenBin(chunk)) {
                let _ = self.tcp_close(cid);
                return;
            }
        }

        if eof_closed {
            let _ = system.send_detached(ActorId(cid.0), owner_pid, DetachedValue::Imm(RED_NIL));
        }
    }
}

impl Drop for IoReactor {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            for (_, l) in st.listeners.drain() {
                poller::deregister(self.poller_fd, l.fd, false);
            }
            for (_, c) in st.conns.drain() {
                poller::deregister(self.poller_fd, c.fd, c.write_armed);
            }
            st.fd_map.clear();
        }
        unsafe {
            let _ = os::close(self.wake_read_fd);
            let _ = os::close(self.wake_write_fd);
            let _ = os::close(self.poller_fd);
        }
    }
}
