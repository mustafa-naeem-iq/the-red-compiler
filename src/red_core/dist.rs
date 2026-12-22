use core::ffi::c_void;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::actor::{ActorId, ActorSystemInner};
use crate::nif::crypto_sys::{hmac_sha256, random_bytes};
use crate::sys::os;
use crate::tls::{TlsClientCtx, TlsConn, TlsHandshakeState, TlsIoResult, TlsServerCtx};
use crate::value::{
    intern_symbol, symbol_name, DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE, RED_UNDEF,
};

const DIST_PROTO_VERSION: u8 = 1;
const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
const MAX_WIRE_DEPTH: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

const MSG_HELLO: u8 = 1;
const MSG_CHALLENGE: u8 = 2;
const MSG_AUTH: u8 = 3;
const MSG_AUTH_OK: u8 = 4;
const MSG_AUTH_ERR: u8 = 5;
const MSG_SEND: u8 = 10;
const MSG_WHEREIS_REQ: u8 = 11;
const MSG_WHEREIS_RESP: u8 = 12;
const MSG_MONITOR_REQ: u8 = 13;
const MSG_DOWN_NOTIFY: u8 = 14;
const MSG_LINK_REQ: u8 = 15;
const MSG_EXIT_SIGNAL: u8 = 16;
const MSG_PING: u8 = 17;
const MSG_PONG: u8 = 18;

const VAL_NIL: u8 = 0;
const VAL_FALSE: u8 = 1;
const VAL_TRUE: u8 = 2;
const VAL_INT: u8 = 3;
const VAL_FLOAT: u8 = 4;
const VAL_SYM: u8 = 5;
const VAL_PID: u8 = 6;
const VAL_STR: u8 = 7;
const VAL_FROZEN_BIN: u8 = 8;
const VAL_ARRAY: u8 = 9;
const VAL_MAP: u8 = 10;
const VAL_OBJECT: u8 = 11;
const VAL_UNDEF: u8 = 12;
const VAL_RANGE: u8 = 13;
const VAL_REGEX: u8 = 14;
const VAL_MAP_DEFAULT: u8 = 15;

/// Configuration for enabling BEAM-style multi-node distribution over TLS on an `ActorSystem`.
#[derive(Clone, Debug)]
pub struct NodeConfig {
    pub name: String,
    pub cookie: String,
    pub listen_addr: String,
    pub cert_path: String,
    pub key_path: String,
    pub ca_cert_path: Option<String>,
    pub heartbeat_interval_ms: u64,
    pub heartbeat_timeout_ms: u64,
}

impl NodeConfig {
    pub fn new(
        name: impl Into<String>,
        cookie: impl Into<String>,
        listen_addr: impl Into<String>,
        cert_path: impl Into<String>,
        key_path: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            cookie: cookie.into(),
            listen_addr: listen_addr.into(),
            cert_path: cert_path.into(),
            key_path: key_path.into(),
            ca_cert_path: None,
            heartbeat_interval_ms: 1000,
            heartbeat_timeout_ms: 3000,
        }
    }
}

#[derive(Default)]
struct NodeSlotTable {
    by_name: HashMap<String, u32>,
    by_slot: HashMap<u32, String>,
    next_slot: u32,
}

impl NodeSlotTable {
    fn new() -> Self {
        Self {
            by_name: HashMap::new(),
            by_slot: HashMap::new(),
            next_slot: 1,
        }
    }

    fn get_or_alloc(&mut self, name: &str) -> u32 {
        if let Some(&slot) = self.by_name.get(name) {
            return slot;
        }
        let slot = self.next_slot.max(1);
        self.next_slot = slot.wrapping_add(1).max(1);
        self.by_name.insert(name.to_string(), slot);
        self.by_slot.insert(slot, name.to_string());
        slot
    }

    fn slot_of(&self, name: &str) -> Option<u32> {
        self.by_name.get(name).copied()
    }

    fn name_of(&self, slot: u32) -> Option<String> {
        self.by_slot.get(&slot).cloned()
    }
}

struct PendingWhereis {
    peer_slot: u32,
    state: Mutex<Option<Option<u32>>>,
    cv: Condvar,
}

struct PeerHandle {
    slot: u32,
    name: String,
    tx: Mutex<VecDeque<Vec<u8>>>,
    wake_write_fd: i32,
    disconnect: AtomicBool,
}

impl PeerHandle {
    fn enqueue_frame(&self, frame: Vec<u8>) -> bool {
        if self.disconnect.load(Ordering::Acquire) {
            return false;
        }
        let mut q = self.tx.lock().unwrap();
        q.push_back(frame);
        drop(q);
        wake_fd(self.wake_write_fd);
        true
    }

    fn signal_disconnect(&self) {
        self.disconnect.store(true, Ordering::Release);
        wake_fd(self.wake_write_fd);
    }
}

impl Drop for PeerHandle {
    fn drop(&mut self) {
        if self.wake_write_fd >= 0 {
            unsafe {
                let _ = os::close(self.wake_write_fd);
            }
            self.wake_write_fd = -1;
        }
    }
}

pub(crate) struct DistRuntime {
    local_name: RwLock<Option<String>>,
    config: Mutex<Option<NodeConfig>>,
    tls_server_ctx: Mutex<Option<Arc<TlsServerCtx>>>,
    tls_client_ctx: Mutex<Option<Arc<TlsClientCtx>>>,
    node_slots: Mutex<NodeSlotTable>,
    peers: Mutex<HashMap<u32, Arc<PeerHandle>>>,
    next_whereis_id: AtomicU64,
    pending_whereis: Mutex<HashMap<u64, Arc<PendingWhereis>>>,
    remote_monitors: Mutex<HashMap<u32, Vec<(ActorId, u32, bool)>>>,
    remote_links: Mutex<HashMap<u32, Vec<(ActorId, u32)>>>,
    shutdown: AtomicBool,
    listener_wake_fd: Mutex<Option<i32>>,
    listener_thread: Mutex<Option<JoinHandle<()>>>,
    peer_threads: Mutex<Vec<JoinHandle<()>>>,
    system_weak: Mutex<Option<Weak<ActorSystemInner>>>,
}

impl DistRuntime {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            local_name: RwLock::new(None),
            config: Mutex::new(None),
            tls_server_ctx: Mutex::new(None),
            tls_client_ctx: Mutex::new(None),
            node_slots: Mutex::new(NodeSlotTable::new()),
            peers: Mutex::new(HashMap::new()),
            next_whereis_id: AtomicU64::new(1),
            pending_whereis: Mutex::new(HashMap::new()),
            remote_monitors: Mutex::new(HashMap::new()),
            remote_links: Mutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
            listener_wake_fd: Mutex::new(None),
            listener_thread: Mutex::new(None),
            peer_threads: Mutex::new(Vec::new()),
            system_weak: Mutex::new(None),
        })
    }

    pub fn bind_system(&self, sys: &Arc<ActorSystemInner>) {
        *self.system_weak.lock().unwrap() = Some(Arc::downgrade(sys));
    }

    pub fn node_name(&self) -> Option<String> {
        self.local_name.read().unwrap().clone()
    }

    pub fn connected_nodes(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .peers
            .lock()
            .unwrap()
            .values()
            .filter(|p| !p.disconnect.load(Ordering::Acquire))
            .map(|p| p.name.clone())
            .collect();
        names.sort();
        names
    }

    pub fn start_node(
        self: &Arc<Self>,
        cfg: NodeConfig,
        system: Arc<ActorSystemInner>,
    ) -> io::Result<SocketAddr> {
        if cfg.name.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "node name cannot be empty",
            ));
        }
        if cfg.cookie.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cluster cookie cannot be empty",
            ));
        }
        if self.local_name.read().unwrap().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "distribution node already started",
            ));
        }

        let server_ctx = Arc::new(TlsServerCtx::from_pem_files(&cfg.cert_path, &cfg.key_path)?);
        let client_ctx = Arc::new(TlsClientCtx::new(cfg.ca_cert_path.as_deref())?);
        let listener = TcpListener::bind(&cfg.listen_addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;

        let (wake_r, wake_w) = create_wake_pipe()?;

        {
            *self.local_name.write().unwrap() = Some(cfg.name.clone());
            *self.config.lock().unwrap() = Some(cfg);
            *self.tls_server_ctx.lock().unwrap() = Some(server_ctx);
            *self.tls_client_ctx.lock().unwrap() = Some(client_ctx);
            *self.listener_wake_fd.lock().unwrap() = Some(wake_w);
        }

        let rt = Arc::clone(self);
        let handle = thread::spawn(move || {
            rt.listener_loop(listener, wake_r, system);
        });
        *self.listener_thread.lock().unwrap() = Some(handle);
        Ok(local_addr)
    }

    pub fn connect_node_from_inner(self: &Arc<Self>, addr: &str) -> io::Result<String> {
        let sys = self
            .system_weak
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "actor system dropped"))?;
        self.connect_node(addr, sys)
    }

    pub fn connect_node(
        self: &Arc<Self>,
        addr: &str,
        system: Arc<ActorSystemInner>,
    ) -> io::Result<String> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "distribution runtime shutting down",
            ));
        }
        let cfg =
            self.config.lock().unwrap().clone().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotConnected, "local node not started")
            })?;
        let client_ctx =
            self.tls_client_ctx.lock().unwrap().clone().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotConnected, "TLS client ctx missing")
            })?;

        let stream = TcpStream::connect(addr)?;
        stream.set_nonblocking(true)?;
        let fd = stream.as_raw_fd();
        let mut tls = TlsConn::new_client(&client_ctx, fd)?;
        drive_handshake_until_done(&mut tls, fd, HANDSHAKE_TIMEOUT)?;

        let peer_name = client_cookie_auth(&mut tls, fd, &cfg.name, &cfg.cookie)?;
        if peer_name == cfg.name {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot connect node to itself",
            ));
        }

        let peer_slot = self.node_slots.lock().unwrap().get_or_alloc(&peer_name);
        self.spawn_peer_thread(
            peer_slot,
            peer_name.clone(),
            tls,
            stream,
            &cfg,
            system,
            true,
        )?;
        Ok(peer_name)
    }

    pub fn disconnect_node(&self, peer_name: &str) -> bool {
        let slot = { self.node_slots.lock().unwrap().slot_of(peer_name) };
        let Some(slot) = slot else {
            return false;
        };
        let handle = { self.peers.lock().unwrap().get(&slot).cloned() };
        if let Some(h) = handle {
            h.signal_disconnect();
            true
        } else {
            false
        }
    }

    pub fn shutdown(&self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(fd) = self.listener_wake_fd.lock().unwrap().take() {
            wake_fd(fd);
            unsafe {
                let _ = os::close(fd);
            }
        }
        let handles: Vec<Arc<PeerHandle>> = self.peers.lock().unwrap().values().cloned().collect();
        for h in handles {
            h.signal_disconnect();
        }
        if let Some(h) = self.listener_thread.lock().unwrap().take() {
            let _ = h.join();
        }
        let threads = std::mem::take(&mut *self.peer_threads.lock().unwrap());
        for t in threads {
            let _ = t.join();
        }
    }

    pub fn send_remote(&self, from: ActorId, to: ActorId, payload: &DetachedValue) -> bool {
        let slot = to.node_slot();
        if slot == 0 {
            return false;
        }
        let Some(local_name) = self.node_name() else {
            return false;
        };
        let peer = { self.peers.lock().unwrap().get(&slot).cloned() };
        let Some(peer) = peer else {
            return false;
        };

        let mut body = Vec::with_capacity(64);
        write_str(&mut body, &local_name);
        body.extend_from_slice(&from.local_part().to_be_bytes());
        body.extend_from_slice(&to.local_part().to_be_bytes());
        let Ok(()) = self.encode_detached(&mut body, payload, &local_name, 0) else {
            return false;
        };
        peer.enqueue_frame(pack_frame(MSG_SEND, &body))
    }

    pub fn whereis_remote(
        &self,
        target_node: &str,
        sym_id: u32,
        timeout: Duration,
    ) -> Option<ActorId> {
        let reg_name = symbol_name(sym_id)?;
        let slot = { self.node_slots.lock().unwrap().slot_of(target_node) }?;
        let peer = { self.peers.lock().unwrap().get(&slot).cloned() }?;

        let req_id = self.next_whereis_id.fetch_add(1, Ordering::Relaxed);
        let waiter = Arc::new(PendingWhereis {
            peer_slot: slot,
            state: Mutex::new(None),
            cv: Condvar::new(),
        });
        self.pending_whereis
            .lock()
            .unwrap()
            .insert(req_id, Arc::clone(&waiter));

        let mut body = Vec::with_capacity(16 + reg_name.len());
        body.extend_from_slice(&req_id.to_be_bytes());
        write_str(&mut body, &reg_name);
        if !peer.enqueue_frame(pack_frame(MSG_WHEREIS_REQ, &body)) {
            self.pending_whereis.lock().unwrap().remove(&req_id);
            return None;
        }

        let deadline = Instant::now() + timeout;
        let mut guard = waiter.state.lock().unwrap();
        let res = loop {
            if let Some(ans) = *guard {
                break ans;
            }
            let now = Instant::now();
            if now >= deadline {
                break None;
            }
            let (g, _) = waiter.cv.wait_timeout(guard, deadline - now).unwrap();
            guard = g;
        };
        drop(guard);
        self.pending_whereis.lock().unwrap().remove(&req_id);

        res.map(|local_pid| ActorId::remote(slot, local_pid))
    }

    pub fn send_monitor(&self, watcher: ActorId, target: ActorId, structured: bool) -> bool {
        let slot = target.node_slot();
        if slot == 0 {
            return false;
        }
        let peer = { self.peers.lock().unwrap().get(&slot).cloned() };
        let Some(peer) = peer else {
            return false;
        };
        {
            let mut rms = self.remote_monitors.lock().unwrap();
            rms.entry(slot)
                .or_default()
                .push((watcher, target.local_part(), structured));
        }
        let mut body = Vec::with_capacity(9);
        body.extend_from_slice(&watcher.local_part().to_be_bytes());
        body.extend_from_slice(&target.local_part().to_be_bytes());
        body.push(u8::from(structured));
        if !peer.enqueue_frame(pack_frame(MSG_MONITOR_REQ, &body)) {
            self.remove_remote_monitor(slot, watcher.local_part(), target.local_part());
            return false;
        }
        true
    }

    pub fn send_down_notify(
        &self,
        watcher: ActorId,
        dead_pid: ActorId,
        reason_code: i64,
        structured: bool,
    ) -> bool {
        let slot = watcher.node_slot();
        if slot == 0 {
            return false;
        }
        let peer = { self.peers.lock().unwrap().get(&slot).cloned() };
        let Some(peer) = peer else {
            return false;
        };
        let mut body = Vec::with_capacity(17);
        body.extend_from_slice(&watcher.local_part().to_be_bytes());
        body.extend_from_slice(&dead_pid.local_part().to_be_bytes());
        body.extend_from_slice(&reason_code.to_be_bytes());
        body.push(u8::from(structured));
        peer.enqueue_frame(pack_frame(MSG_DOWN_NOTIFY, &body))
    }

    pub fn send_link(&self, a: ActorId, b: ActorId) -> bool {
        let slot = b.node_slot();
        if slot == 0 {
            return false;
        }
        let peer = { self.peers.lock().unwrap().get(&slot).cloned() };
        let Some(peer) = peer else {
            return false;
        };
        self.add_remote_link(slot, a, b.local_part());
        let mut body = Vec::with_capacity(8);
        body.extend_from_slice(&a.local_part().to_be_bytes());
        body.extend_from_slice(&b.local_part().to_be_bytes());
        if !peer.enqueue_frame(pack_frame(MSG_LINK_REQ, &body)) {
            self.remove_remote_link(slot, a.local_part(), b.local_part());
            return false;
        }
        true
    }

    pub fn send_exit_signal(&self, dead_pid: ActorId, target: ActorId, reason_code: i64) -> bool {
        let slot = target.node_slot();
        if slot == 0 {
            return false;
        }
        self.remove_remote_link(slot, target.local_part(), dead_pid.local_part());
        let peer = { self.peers.lock().unwrap().get(&slot).cloned() };
        let Some(peer) = peer else {
            return false;
        };
        let mut body = Vec::with_capacity(16);
        body.extend_from_slice(&dead_pid.local_part().to_be_bytes());
        body.extend_from_slice(&target.local_part().to_be_bytes());
        body.extend_from_slice(&reason_code.to_be_bytes());
        peer.enqueue_frame(pack_frame(MSG_EXIT_SIGNAL, &body))
    }

    pub fn add_remote_link(&self, slot: u32, local_actor: ActorId, remote_local: u32) {
        let mut rls = self.remote_links.lock().unwrap();
        let entry = rls.entry(slot).or_default();
        if !entry
            .iter()
            .any(|&(a, r)| a == local_actor && r == remote_local)
        {
            entry.push((local_actor, remote_local));
        }
    }

    fn remove_remote_monitor(&self, slot: u32, watcher_local: u32, dead_local: u32) {
        let mut rms = self.remote_monitors.lock().unwrap();
        if let Some(list) = rms.get_mut(&slot) {
            if let Some(pos) = list
                .iter()
                .position(|&(w, t, _)| w.local_part() == watcher_local && t == dead_local)
            {
                list.remove(pos);
            }
        }
    }

    fn remove_remote_link(&self, slot: u32, target_local: u32, dead_local: u32) {
        let mut rls = self.remote_links.lock().unwrap();
        if let Some(list) = rls.get_mut(&slot) {
            list.retain(|&(a, r)| !(a.local_part() == target_local && r == dead_local));
        }
    }

    fn listener_loop(
        self: Arc<Self>,
        listener: TcpListener,
        wake_r: i32,
        system: Arc<ActorSystemInner>,
    ) {
        let lfd = listener.as_raw_fd();
        let mut accept_threads: Vec<JoinHandle<()>> = Vec::new();
        while !self.shutdown.load(Ordering::Acquire) {
            let mut pfds = [
                os::PollFd {
                    fd: lfd,
                    events: os::POLLIN,
                    revents: 0,
                },
                os::PollFd {
                    fd: wake_r,
                    events: os::POLLIN,
                    revents: 0,
                },
            ];
            let rc = unsafe { os::poll(pfds.as_mut_ptr(), pfds.len() as _, 50) };
            if self.shutdown.load(Ordering::Acquire) {
                break;
            }
            if rc <= 0 {
                continue;
            }
            if (pfds[1].revents & os::POLLIN) != 0 {
                drain_pipe(wake_r);
            }
            if (pfds[0].revents & os::POLLIN) != 0 {
                loop {
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            let rt = Arc::clone(&self);
                            let sys = Arc::clone(&system);
                            accept_threads.push(thread::spawn(move || {
                                rt.handle_accepted(stream, sys);
                            }));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
            }
        }
        unsafe {
            let _ = os::close(wake_r);
        }
        for t in accept_threads {
            let _ = t.join();
        }
    }

    fn handle_accepted(self: Arc<Self>, stream: TcpStream, system: Arc<ActorSystemInner>) {
        if self.shutdown.load(Ordering::Acquire) {
            return;
        }
        let Some(cfg) = self.config.lock().unwrap().clone() else {
            return;
        };
        let Some(server_ctx) = self.tls_server_ctx.lock().unwrap().clone() else {
            return;
        };
        if stream.set_nonblocking(true).is_err() {
            return;
        }
        let fd = stream.as_raw_fd();
        let Ok(mut tls) = TlsConn::new_server(&server_ctx, fd) else {
            return;
        };
        if drive_handshake_until_done(&mut tls, fd, HANDSHAKE_TIMEOUT).is_err() {
            return;
        }
        let Ok(client_name) = server_cookie_auth(&mut tls, fd, &cfg.name, &cfg.cookie) else {
            return;
        };
        if client_name == cfg.name {
            return;
        }
        let peer_slot = self.node_slots.lock().unwrap().get_or_alloc(&client_name);
        let _ = self.spawn_peer_thread(peer_slot, client_name, tls, stream, &cfg, system, false);
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_peer_thread(
        self: &Arc<Self>,
        slot: u32,
        peer_name: String,
        tls: TlsConn,
        stream: TcpStream,
        cfg: &NodeConfig,
        system: Arc<ActorSystemInner>,
        wait_for_spawn: bool,
    ) -> io::Result<()> {
        let (wake_r, wake_w) = create_wake_pipe()?;
        let handle = Arc::new(PeerHandle {
            slot,
            name: peer_name,
            tx: Mutex::new(VecDeque::new()),
            wake_write_fd: wake_w,
            disconnect: AtomicBool::new(false),
        });
        {
            let mut peers = self.peers.lock().unwrap();
            if let Some(prev) = peers.insert(slot, Arc::clone(&handle)) {
                prev.signal_disconnect();
            }
        }
        let rt = Arc::clone(self);
        let h_cloned = Arc::clone(&handle);
        let hb_interval = Duration::from_millis(cfg.heartbeat_interval_ms.max(50));
        let hb_timeout = Duration::from_millis(cfg.heartbeat_timeout_ms.max(150));

        if wait_for_spawn {
            let t = thread::spawn(move || {
                rt.run_peer_loop(
                    h_cloned,
                    tls,
                    stream,
                    wake_r,
                    hb_interval,
                    hb_timeout,
                    system,
                );
            });
            self.peer_threads.lock().unwrap().push(t);
        } else {
            // Accepted connection already runs on its own dedicated thread.
            rt.run_peer_loop(
                h_cloned,
                tls,
                stream,
                wake_r,
                hb_interval,
                hb_timeout,
                system,
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_peer_loop(
        self: Arc<Self>,
        handle: Arc<PeerHandle>,
        mut tls: TlsConn,
        stream: TcpStream,
        wake_r: i32,
        hb_interval: Duration,
        hb_timeout: Duration,
        system: Arc<ActorSystemInner>,
    ) {
        let peer_fd = stream.as_raw_fd();
        let mut rx_buf: Vec<u8> = Vec::with_capacity(8192);
        let mut read_tmp = [0u8; 8192];
        let mut current_tx: Option<(Vec<u8>, usize)> = None;
        let mut last_rx = Instant::now();
        let mut last_ping = Instant::now();
        let mut ping_seq: u64 = 1;
        let mut want_write = false;

        'outer: loop {
            if self.shutdown.load(Ordering::Acquire) || handle.disconnect.load(Ordering::Acquire) {
                break;
            }

            if current_tx.is_none() {
                if let Some(next) = handle.tx.lock().unwrap().pop_front() {
                    current_tx = Some((next, 0));
                }
            }
            let has_pending_write = current_tx.is_some() || !handle.tx.lock().unwrap().is_empty();
            let mut peer_events = os::POLLIN;
            if want_write || has_pending_write {
                peer_events |= os::POLLOUT;
            }

            let mut pfds = [
                os::PollFd {
                    fd: peer_fd,
                    events: peer_events,
                    revents: 0,
                },
                os::PollFd {
                    fd: wake_r,
                    events: os::POLLIN,
                    revents: 0,
                },
            ];
            let _ = unsafe { os::poll(pfds.as_mut_ptr(), pfds.len() as _, 25) };

            if self.shutdown.load(Ordering::Acquire) || handle.disconnect.load(Ordering::Acquire) {
                break;
            }
            if (pfds[1].revents & os::POLLIN) != 0 {
                drain_pipe(wake_r);
            }

            want_write = false;
            loop {
                if current_tx.is_none() {
                    current_tx = handle.tx.lock().unwrap().pop_front().map(|v| (v, 0));
                }
                let Some((buf, off)) = current_tx.as_mut() else {
                    break;
                };
                match tls.write(&buf[*off..]) {
                    TlsIoResult::Ok(n) => {
                        *off += n;
                        if *off >= buf.len() {
                            current_tx = None;
                        }
                    }
                    TlsIoResult::WantWrite => {
                        want_write = true;
                        break;
                    }
                    TlsIoResult::WantRead => break,
                    TlsIoResult::Eof | TlsIoResult::Error => break 'outer,
                }
            }

            loop {
                match tls.read(&mut read_tmp) {
                    TlsIoResult::Ok(n) => {
                        rx_buf.extend_from_slice(&read_tmp[..n]);
                        last_rx = Instant::now();
                    }
                    TlsIoResult::WantRead => break,
                    TlsIoResult::WantWrite => {
                        want_write = true;
                        break;
                    }
                    TlsIoResult::Eof | TlsIoResult::Error => break 'outer,
                }
            }

            while let Some((msg_type, body)) = pop_frame(&mut rx_buf) {
                match msg_type {
                    MSG_SEND => self.handle_inbound_send(handle.slot, &body, &system),
                    MSG_WHEREIS_REQ => self.handle_inbound_whereis_req(&handle, &body, &system),
                    MSG_WHEREIS_RESP => self.handle_inbound_whereis_resp(&body),
                    MSG_MONITOR_REQ => self.handle_inbound_monitor(handle.slot, &body, &system),
                    MSG_DOWN_NOTIFY => self.handle_inbound_down(handle.slot, &body, &system),
                    MSG_LINK_REQ => self.handle_inbound_link(handle.slot, &body, &system),
                    MSG_EXIT_SIGNAL => self.handle_inbound_exit(handle.slot, &body, &system),
                    MSG_PING => {
                        if body.len() == 8 {
                            let _ = handle.enqueue_frame(pack_frame(MSG_PONG, &body));
                        }
                    }
                    MSG_PONG => {}
                    _ => {}
                }
            }

            if last_rx.elapsed() >= hb_timeout {
                break;
            }
            if last_ping.elapsed() >= hb_interval {
                let mut b = [0u8; 8];
                b.copy_from_slice(&ping_seq.to_be_bytes());
                ping_seq = ping_seq.wrapping_add(1);
                let _ = handle.enqueue_frame(pack_frame(MSG_PING, &b));
                last_ping = Instant::now();
            }
        }

        // Drop TLS before TcpStream closes so SSL_shutdown emits close_notify while fd is valid.
        drop(tls);
        drop(stream);
        unsafe {
            let _ = os::close(wake_r);
        }
        self.on_peer_disconnected(&handle, &system);
    }

    fn on_peer_disconnected(&self, handle: &Arc<PeerHandle>, system: &ActorSystemInner) {
        let slot = handle.slot;
        let removed = {
            let mut peers = self.peers.lock().unwrap();
            if peers.get(&slot).is_some_and(|cur| Arc::ptr_eq(cur, handle)) {
                peers.remove(&slot);
                true
            } else {
                false
            }
        };
        if !removed {
            return;
        }

        let waiters: Vec<Arc<PendingWhereis>> = {
            let pw = self.pending_whereis.lock().unwrap();
            pw.values()
                .filter(|w| w.peer_slot == slot)
                .cloned()
                .collect()
        };
        for w in waiters {
            let mut st = w.state.lock().unwrap();
            if st.is_none() {
                *st = Some(None);
                w.cv.notify_all();
            }
        }

        let mons = self
            .remote_monitors
            .lock()
            .unwrap()
            .remove(&slot)
            .unwrap_or_default();
        for (watcher, dead_local, structured) in mons {
            let dead_remote = ActorId::remote(slot, dead_local);
            system.deliver_remote_down(watcher.local_part(), dead_remote, -11, structured);
        }

        let links = self
            .remote_links
            .lock()
            .unwrap()
            .remove(&slot)
            .unwrap_or_default();
        for (local_actor, dead_local) in links {
            let dead_remote = ActorId::remote(slot, dead_local);
            system.deliver_remote_exit(dead_remote, local_actor.local_part(), -11);
        }
    }

    fn handle_inbound_send(&self, peer_slot: u32, body: &[u8], system: &ActorSystemInner) {
        let mut r = WireReader::new(body);
        let Ok(from_node) = r.read_str() else {
            return;
        };
        let Ok(from_local) = r.read_u32() else {
            return;
        };
        let Ok(to_local) = r.read_u32() else {
            return;
        };
        let Some(local_name) = self.node_name() else {
            return;
        };
        let Ok(payload) = self.decode_detached(&mut r, &local_name, 0) else {
            return;
        };
        let from_pid = if from_node == local_name {
            ActorId::local(from_local)
        } else {
            let slot = self.node_slots.lock().unwrap().get_or_alloc(&from_node);
            let _ = peer_slot;
            ActorId::remote(slot, from_local)
        };
        system.deliver_remote_message(from_pid, ActorId::local(to_local), payload);
    }

    fn handle_inbound_whereis_req(
        &self,
        handle: &Arc<PeerHandle>,
        body: &[u8],
        system: &ActorSystemInner,
    ) {
        let mut r = WireReader::new(body);
        let Ok(req_id) = r.read_u64() else {
            return;
        };
        let Ok(reg_name) = r.read_str() else {
            return;
        };
        let sym_id = intern_symbol(&reg_name);
        let found = system.whereis(sym_id).filter(|p| !p.is_remote());
        let mut resp = Vec::with_capacity(13);
        resp.extend_from_slice(&req_id.to_be_bytes());
        if let Some(pid) = found {
            resp.push(1);
            resp.extend_from_slice(&pid.local_part().to_be_bytes());
        } else {
            resp.push(0);
            resp.extend_from_slice(&0u32.to_be_bytes());
        }
        let _ = handle.enqueue_frame(pack_frame(MSG_WHEREIS_RESP, &resp));
    }

    fn handle_inbound_whereis_resp(&self, body: &[u8]) {
        let mut r = WireReader::new(body);
        let Ok(req_id) = r.read_u64() else {
            return;
        };
        let Ok(found) = r.read_u8() else {
            return;
        };
        let Ok(local_pid) = r.read_u32() else {
            return;
        };
        let waiter = { self.pending_whereis.lock().unwrap().get(&req_id).cloned() };
        if let Some(w) = waiter {
            let mut st = w.state.lock().unwrap();
            *st = Some(if found != 0 { Some(local_pid) } else { None });
            w.cv.notify_all();
        }
    }

    fn handle_inbound_monitor(&self, peer_slot: u32, body: &[u8], system: &ActorSystemInner) {
        let mut r = WireReader::new(body);
        let Ok(watcher_local) = r.read_u32() else {
            return;
        };
        let Ok(target_local) = r.read_u32() else {
            return;
        };
        let Ok(structured) = r.read_u8() else {
            return;
        };
        system.register_remote_monitor(peer_slot, watcher_local, target_local, structured != 0);
    }

    fn handle_inbound_down(&self, peer_slot: u32, body: &[u8], system: &ActorSystemInner) {
        let mut r = WireReader::new(body);
        let Ok(watcher_local) = r.read_u32() else {
            return;
        };
        let Ok(dead_local) = r.read_u32() else {
            return;
        };
        let Ok(reason_code) = r.read_i64() else {
            return;
        };
        let Ok(structured) = r.read_u8() else {
            return;
        };
        self.remove_remote_monitor(peer_slot, watcher_local, dead_local);
        system.deliver_remote_down(
            watcher_local,
            ActorId::remote(peer_slot, dead_local),
            reason_code,
            structured != 0,
        );
    }

    fn handle_inbound_link(&self, peer_slot: u32, body: &[u8], system: &ActorSystemInner) {
        let mut r = WireReader::new(body);
        let Ok(remote_a_local) = r.read_u32() else {
            return;
        };
        let Ok(target_b_local) = r.read_u32() else {
            return;
        };
        system.register_remote_link(peer_slot, remote_a_local, target_b_local);
    }

    fn handle_inbound_exit(&self, peer_slot: u32, body: &[u8], system: &ActorSystemInner) {
        let mut r = WireReader::new(body);
        let Ok(dead_local) = r.read_u32() else {
            return;
        };
        let Ok(target_local) = r.read_u32() else {
            return;
        };
        let Ok(reason_code) = r.read_i64() else {
            return;
        };
        self.remove_remote_link(peer_slot, target_local, dead_local);
        system.deliver_remote_exit(
            ActorId::remote(peer_slot, dead_local),
            target_local,
            reason_code,
        );
    }

    fn encode_detached(
        &self,
        out: &mut Vec<u8>,
        val: &DetachedValue,
        local_name: &str,
        depth: usize,
    ) -> Result<(), ()> {
        if depth >= MAX_WIRE_DEPTH {
            return Err(());
        }
        match val {
            DetachedValue::Imm(raw) => {
                let rv = RedValue(*raw);
                if rv.is_nil() {
                    out.push(VAL_NIL);
                } else if *raw == RED_FALSE {
                    out.push(VAL_FALSE);
                } else if *raw == RED_TRUE {
                    out.push(VAL_TRUE);
                } else if *raw == RED_UNDEF {
                    out.push(VAL_UNDEF);
                } else if let Some(n) = rv.as_int() {
                    out.push(VAL_INT);
                    out.extend_from_slice(&n.to_be_bytes());
                } else if let Some(sym_id) = rv.as_symbol() {
                    let sname = symbol_name(sym_id).ok_or(())?;
                    out.push(VAL_SYM);
                    write_str(out, &sname);
                } else if let Some(pid_raw) = rv.as_pid() {
                    let pid = ActorId(pid_raw);
                    let node_name = if pid.is_remote() {
                        self.node_slots
                            .lock()
                            .unwrap()
                            .name_of(pid.node_slot())
                            .ok_or(())?
                    } else {
                        local_name.to_string()
                    };
                    out.push(VAL_PID);
                    write_str(out, &node_name);
                    out.extend_from_slice(&pid.local_part().to_be_bytes());
                } else {
                    out.push(VAL_INT);
                    out.extend_from_slice(&raw.to_be_bytes());
                }
            }
            DetachedValue::Float(f) => {
                out.push(VAL_FLOAT);
                out.extend_from_slice(&f.to_bits().to_be_bytes());
            }
            DetachedValue::Str(s) => {
                out.push(VAL_STR);
                write_str(out, s);
            }
            DetachedValue::FrozenBin(b) => {
                out.push(VAL_FROZEN_BIN);
                out.extend_from_slice(&(b.len() as u32).to_be_bytes());
                out.extend_from_slice(b);
            }
            DetachedValue::Array(items) => {
                out.push(VAL_ARRAY);
                out.extend_from_slice(&(items.len() as u32).to_be_bytes());
                for item in items {
                    self.encode_detached(out, item, local_name, depth + 1)?;
                }
            }
            DetachedValue::Map(entries) => {
                out.push(VAL_MAP);
                out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
                for (k, v) in entries {
                    self.encode_detached(out, k, local_name, depth + 1)?;
                    self.encode_detached(out, v, local_name, depth + 1)?;
                }
            }
            DetachedValue::MapWithDefault {
                entries,
                default_val,
            } => {
                out.push(VAL_MAP_DEFAULT);
                self.encode_detached(out, default_val, local_name, depth + 1)?;
                out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
                for (k, v) in entries {
                    self.encode_detached(out, k, local_name, depth + 1)?;
                    self.encode_detached(out, v, local_name, depth + 1)?;
                }
            }
            DetachedValue::Object { class_id, fields } => {
                let cname = symbol_name(*class_id).ok_or(())?;
                out.push(VAL_OBJECT);
                write_str(out, &cname);
                out.extend_from_slice(&(fields.len() as u32).to_be_bytes());
                for (fid, v) in fields {
                    let fname = symbol_name(*fid).ok_or(())?;
                    write_str(out, &fname);
                    self.encode_detached(out, v, local_name, depth + 1)?;
                }
            }
            DetachedValue::Closure { .. } => return Err(()),
            DetachedValue::Range {
                start,
                end,
                exclusive,
            } => {
                out.push(VAL_RANGE);
                out.extend_from_slice(&start.to_be_bytes());
                out.extend_from_slice(&end.to_be_bytes());
                out.push(u8::from(*exclusive));
            }
            DetachedValue::Regex { pattern, flags } => {
                out.push(VAL_REGEX);
                write_str(out, pattern);
                out.push(*flags);
            }
        }
        Ok(())
    }

    fn decode_detached(
        &self,
        r: &mut WireReader<'_>,
        local_name: &str,
        depth: usize,
    ) -> Result<DetachedValue, ()> {
        if depth >= MAX_WIRE_DEPTH {
            return Err(());
        }
        let tag = r.read_u8()?;
        match tag {
            VAL_NIL => Ok(DetachedValue::Imm(RED_NIL)),
            VAL_FALSE => Ok(DetachedValue::Imm(RED_FALSE)),
            VAL_TRUE => Ok(DetachedValue::Imm(RED_TRUE)),
            VAL_UNDEF => Ok(DetachedValue::Imm(RED_UNDEF)),
            VAL_INT => Ok(DetachedValue::Imm(RedValue::from_int(r.read_i64()?).0)),
            VAL_FLOAT => Ok(DetachedValue::Float(f64::from_bits(r.read_u64()?))),
            VAL_SYM => {
                let s = r.read_str()?;
                Ok(DetachedValue::Imm(
                    RedValue::from_symbol(intern_symbol(&s)).0,
                ))
            }
            VAL_PID => {
                let node_name = r.read_str()?;
                let local_pid = r.read_u32()?;
                let pid = if node_name == local_name {
                    ActorId::local(local_pid)
                } else {
                    let slot = self.node_slots.lock().unwrap().get_or_alloc(&node_name);
                    ActorId::remote(slot, local_pid)
                };
                Ok(DetachedValue::Imm(RedValue::from_pid(pid.0).0))
            }
            VAL_STR => Ok(DetachedValue::Str(r.read_str()?)),
            VAL_FROZEN_BIN => {
                let len = r.read_u32()? as usize;
                let bytes = r.read_bytes(len)?;
                Ok(DetachedValue::FrozenBin(Arc::from(bytes)))
            }
            VAL_ARRAY => {
                let count = r.read_u32()? as usize;
                if count > 1_000_000 {
                    return Err(());
                }
                let mut items = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    items.push(self.decode_detached(r, local_name, depth + 1)?);
                }
                Ok(DetachedValue::Array(items))
            }
            VAL_MAP => {
                let count = r.read_u32()? as usize;
                if count > 1_000_000 {
                    return Err(());
                }
                let mut entries = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    let k = self.decode_detached(r, local_name, depth + 1)?;
                    let v = self.decode_detached(r, local_name, depth + 1)?;
                    entries.push((k, v));
                }
                Ok(DetachedValue::Map(entries))
            }
            VAL_MAP_DEFAULT => {
                let default_val = Box::new(self.decode_detached(r, local_name, depth + 1)?);
                let count = r.read_u32()? as usize;
                if count > 1_000_000 {
                    return Err(());
                }
                let mut entries = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    let k = self.decode_detached(r, local_name, depth + 1)?;
                    let v = self.decode_detached(r, local_name, depth + 1)?;
                    entries.push((k, v));
                }
                Ok(DetachedValue::MapWithDefault {
                    entries,
                    default_val,
                })
            }
            VAL_OBJECT => {
                let cname = r.read_str()?;
                let class_id = intern_symbol(&cname);
                let count = r.read_u32()? as usize;
                if count > 1_000_000 {
                    return Err(());
                }
                let mut fields = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    let fname = r.read_str()?;
                    let fid = intern_symbol(&fname);
                    let v = self.decode_detached(r, local_name, depth + 1)?;
                    fields.push((fid, v));
                }
                Ok(DetachedValue::Object { class_id, fields })
            }
            VAL_RANGE => {
                let start = r.read_i64()?;
                let end = r.read_i64()?;
                let excl_b = r.read_bytes(1)?[0];
                Ok(DetachedValue::Range {
                    start,
                    end,
                    exclusive: excl_b != 0,
                })
            }
            VAL_REGEX => {
                let pattern = r.read_str()?;
                let flags = r.read_bytes(1)?[0];
                Ok(DetachedValue::Regex { pattern, flags })
            }
            _ => Err(()),
        }
    }
}

fn create_wake_pipe() -> io::Result<(i32, i32)> {
    let mut fds = [0i32; 2];
    if unsafe { os::pipe(fds.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    for &fd in &fds {
        let rc = unsafe {
            let flags = os::fcntl(fd, os::F_GETFL);
            if flags < 0 {
                -1
            } else {
                os::fcntl(fd, os::F_SETFL, flags | os::O_NONBLOCK)
            }
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                let _ = os::close(fds[0]);
                let _ = os::close(fds[1]);
            }
            return Err(err);
        }
    }
    Ok((fds[0], fds[1]))
}

fn wake_fd(fd: i32) {
    if fd >= 0 {
        let byte: u8 = 1;
        unsafe {
            let _ = os::write(fd, (&byte as *const u8) as *const c_void, 1);
        }
    }
}

fn drain_pipe(fd: i32) {
    let mut buf = [0u8; 64];
    loop {
        let rc = unsafe { os::read(fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if rc <= 0 {
            break;
        }
    }
}

fn poll_fd_wait(fd: i32, want_write: bool, deadline: Instant) -> io::Result<()> {
    let now = Instant::now();
    if now >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "TLS handshake timeout",
        ));
    }
    let rem_ms = deadline
        .saturating_duration_since(now)
        .as_millis()
        .clamp(1, i32::MAX as u128) as i32;
    let mut pfd = os::PollFd {
        fd,
        events: if want_write { os::POLLOUT } else { os::POLLIN },
        revents: 0,
    };
    let rc = unsafe { os::poll(&mut pfd as *mut os::PollFd, 1, rem_ms) };
    if rc == 0 {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "TLS handshake timed out",
        ));
    }
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drive_handshake_until_done(tls: &mut TlsConn, fd: i32, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match tls.drive_handshake() {
            TlsHandshakeState::Done => return Ok(()),
            TlsHandshakeState::WantRead => poll_fd_wait(fd, false, deadline)?,
            TlsHandshakeState::WantWrite => poll_fd_wait(fd, true, deadline)?,
            TlsHandshakeState::Error => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "TLS handshake failed",
                ))
            }
        }
    }
}

fn tls_write_all_blocking(
    tls: &mut TlsConn,
    fd: i32,
    bytes: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    let mut off = 0usize;
    while off < bytes.len() {
        match tls.write(&bytes[off..]) {
            TlsIoResult::Ok(n) => off += n,
            TlsIoResult::WantRead => poll_fd_wait(fd, false, deadline)?,
            TlsIoResult::WantWrite => poll_fd_wait(fd, true, deadline)?,
            TlsIoResult::Eof | TlsIoResult::Error => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "TLS write aborted during handshake",
                ))
            }
        }
    }
    Ok(())
}

fn tls_read_frame_blocking(
    tls: &mut TlsConn,
    fd: i32,
    rx_buf: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<(u8, Vec<u8>)> {
    let mut tmp = [0u8; 4096];
    loop {
        if let Some(frame) = pop_frame(rx_buf) {
            return Ok(frame);
        }
        match tls.read(&mut tmp) {
            TlsIoResult::Ok(n) => rx_buf.extend_from_slice(&tmp[..n]),
            TlsIoResult::WantRead => poll_fd_wait(fd, false, deadline)?,
            TlsIoResult::WantWrite => poll_fd_wait(fd, true, deadline)?,
            TlsIoResult::Eof | TlsIoResult::Error => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "TLS EOF during cluster auth",
                ))
            }
        }
    }
}

fn compute_cookie_mac(
    cookie: &str,
    tag: &[u8],
    a_name: &str,
    b_name: &str,
    nonce_a: &[u8; 16],
    nonce_b: &[u8; 16],
) -> io::Result<[u8; 32]> {
    let mut msg = Vec::with_capacity(tag.len() + a_name.len() + b_name.len() + 34);
    msg.extend_from_slice(tag);
    write_str(&mut msg, a_name);
    write_str(&mut msg, b_name);
    msg.extend_from_slice(nonce_a);
    msg.extend_from_slice(nonce_b);
    hmac_sha256(cookie.as_bytes(), &msg).map_err(|e| io::Error::new(io::ErrorKind::Other, e))
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn client_cookie_auth(
    tls: &mut TlsConn,
    fd: i32,
    local_name: &str,
    cookie: &str,
) -> io::Result<String> {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut client_nonce = [0u8; 16];
    random_bytes(&mut client_nonce).map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

    let mut hello = Vec::with_capacity(32);
    hello.push(DIST_PROTO_VERSION);
    write_str(&mut hello, local_name);
    hello.extend_from_slice(&client_nonce);
    tls_write_all_blocking(tls, fd, &pack_frame(MSG_HELLO, &hello), deadline)?;

    let mut rx_buf = Vec::with_capacity(1024);
    let (mtype, body) = tls_read_frame_blocking(tls, fd, &mut rx_buf, deadline)?;
    if mtype == MSG_AUTH_ERR {
        let mut r = WireReader::new(&body);
        let msg = r.read_str().unwrap_or_else(|_| "auth rejected".to_string());
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, msg));
    }
    if mtype != MSG_CHALLENGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected challenge frame",
        ));
    }
    let mut r = WireReader::new(&body);
    let server_name = r
        .read_str()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad server name"))?;
    let server_nonce = r
        .read_fixed_16()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad server nonce"))?;
    let server_mac = r
        .read_fixed_32()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad server mac"))?;

    let expected_server_mac = compute_cookie_mac(
        cookie,
        b"RED-DIST-S",
        &server_name,
        local_name,
        &client_nonce,
        &server_nonce,
    )?;
    if !ct_eq_32(&server_mac, &expected_server_mac) {
        let mut err_body = Vec::new();
        write_str(&mut err_body, "bad server cookie");
        let _ = tls_write_all_blocking(tls, fd, &pack_frame(MSG_AUTH_ERR, &err_body), deadline);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cluster cookie mismatch (server challenge failed)",
        ));
    }

    let client_mac = compute_cookie_mac(
        cookie,
        b"RED-DIST-C",
        local_name,
        &server_name,
        &server_nonce,
        &client_nonce,
    )?;
    tls_write_all_blocking(tls, fd, &pack_frame(MSG_AUTH, &client_mac), deadline)?;

    let (ok_type, ok_body) = tls_read_frame_blocking(tls, fd, &mut rx_buf, deadline)?;
    if ok_type != MSG_AUTH_OK {
        let mut er = WireReader::new(&ok_body);
        let reason = er
            .read_str()
            .unwrap_or_else(|_| "cluster cookie rejected".to_string());
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
    }
    Ok(server_name)
}

fn server_cookie_auth(
    tls: &mut TlsConn,
    fd: i32,
    local_name: &str,
    cookie: &str,
) -> io::Result<String> {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut rx_buf = Vec::with_capacity(1024);

    let (mtype, body) = tls_read_frame_blocking(tls, fd, &mut rx_buf, deadline)?;
    if mtype != MSG_HELLO {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected hello frame",
        ));
    }
    let mut r = WireReader::new(&body);
    let ver = r
        .read_u8()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad version"))?;
    if ver != DIST_PROTO_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported distribution version",
        ));
    }
    let client_name = r
        .read_str()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad client name"))?;
    let client_nonce = r
        .read_fixed_16()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad client nonce"))?;

    let mut server_nonce = [0u8; 16];
    random_bytes(&mut server_nonce).map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

    let server_mac = compute_cookie_mac(
        cookie,
        b"RED-DIST-S",
        local_name,
        &client_name,
        &client_nonce,
        &server_nonce,
    )?;
    let mut challenge = Vec::with_capacity(64);
    write_str(&mut challenge, local_name);
    challenge.extend_from_slice(&server_nonce);
    challenge.extend_from_slice(&server_mac);
    tls_write_all_blocking(tls, fd, &pack_frame(MSG_CHALLENGE, &challenge), deadline)?;

    let (auth_type, auth_body) = tls_read_frame_blocking(tls, fd, &mut rx_buf, deadline)?;
    if auth_type != MSG_AUTH {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected auth response",
        ));
    }
    let mut ar = WireReader::new(&auth_body);
    let client_mac = ar
        .read_fixed_32()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad client mac"))?;
    let expected_client_mac = compute_cookie_mac(
        cookie,
        b"RED-DIST-C",
        &client_name,
        local_name,
        &server_nonce,
        &client_nonce,
    )?;
    if !ct_eq_32(&client_mac, &expected_client_mac) {
        let mut err_body = Vec::new();
        write_str(&mut err_body, "bad cluster cookie");
        let _ = tls_write_all_blocking(tls, fd, &pack_frame(MSG_AUTH_ERR, &err_body), deadline);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "client cluster cookie rejected",
        ));
    }

    tls_write_all_blocking(tls, fd, &pack_frame(MSG_AUTH_OK, &[]), deadline)?;
    Ok(client_name)
}

fn pack_frame(msg_type: u8, body: &[u8]) -> Vec<u8> {
    let payload_len = 1usize + body.len();
    let mut out = Vec::with_capacity(4 + payload_len);
    out.extend_from_slice(&(payload_len as u32).to_be_bytes());
    out.push(msg_type);
    out.extend_from_slice(body);
    out
}

fn pop_frame(buf: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    if buf.len() < 5 {
        return None;
    }
    let len = u32::from_be_bytes(buf[0..4].try_into().ok()?) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        buf.clear();
        return None;
    }
    let total = 4 + len;
    if buf.len() < total {
        return None;
    }
    let msg_type = buf[4];
    let body = buf[5..total].to_vec();
    buf.drain(..total);
    Some((msg_type, body))
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], ()> {
        let end = self.pos.checked_add(len).ok_or(())?;
        if end > self.buf.len() {
            return Err(());
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn read_u8(&mut self) -> Result<u8, ()> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, ()> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes(b.try_into().map_err(|_| ())?))
    }

    fn read_u64(&mut self) -> Result<u64, ()> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_be_bytes(b.try_into().map_err(|_| ())?))
    }

    fn read_i64(&mut self) -> Result<i64, ()> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_be_bytes(b.try_into().map_err(|_| ())?))
    }

    fn read_str(&mut self) -> Result<String, ()> {
        let len = self.read_u32()? as usize;
        if len > MAX_FRAME_LEN {
            return Err(());
        }
        let b = self.read_bytes(len)?;
        String::from_utf8(b.to_vec()).map_err(|_| ())
    }

    fn read_fixed_16(&mut self) -> Result<[u8; 16], ()> {
        let b = self.read_bytes(16)?;
        b.try_into().map_err(|_| ())
    }

    fn read_fixed_32(&mut self) -> Result<[u8; 32], ()> {
        let b = self.read_bytes(32)?;
        b.try_into().map_err(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wire_roundtrip_map_with_default() {
        let dist = DistRuntime::new();
        let val = DetachedValue::MapWithDefault {
            entries: vec![(
                DetachedValue::Str("k".to_string()),
                DetachedValue::Imm(RedValue::from_int(7).0),
            )],
            default_val: Box::new(DetachedValue::Str("fallback".to_string())),
        };
        let mut buf = Vec::new();
        dist.encode_detached(&mut buf, &val, "node@a", 0)
            .expect("encode");
        let mut reader = WireReader::new(&buf);
        let decoded = dist.decode_detached(&mut reader, "node@b", 0).expect("decode");
        assert_eq!(decoded, val);
    }
}
