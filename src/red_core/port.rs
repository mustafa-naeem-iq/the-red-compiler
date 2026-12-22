use core::ffi::c_void;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::nif::{json_generate_val, json_parse_str};
use crate::sys::os;
use crate::value::{symbol_name, DetachedValue, RedValue, RED_NIL, RED_TRUE};

const MAX_PORT_FRAME: usize = 16 * 1024 * 1024;

/// Configuration for a pool of supervised external polyglot worker processes ("Brick 3 Ports").
#[derive(Clone, Debug)]
pub struct PortPoolConfig {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub pool_size: usize,
    pub default_timeout_ms: u64,
    pub max_restarts: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortMetrics {
    pub calls: u64,
    pub crashes: u64,
    pub timeouts: u64,
    pub restarts: u64,
}

struct AtomicPortMetrics {
    calls: AtomicU64,
    crashes: AtomicU64,
    timeouts: AtomicU64,
    restarts: AtomicU64,
}

impl AtomicPortMetrics {
    fn new() -> Self {
        Self {
            calls: AtomicU64::new(0),
            crashes: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            restarts: AtomicU64::new(0),
        }
    }

    fn snapshot(&self) -> PortMetrics {
        PortMetrics {
            calls: self.calls.load(Ordering::Relaxed),
            crashes: self.crashes.load(Ordering::Relaxed),
            timeouts: self.timeouts.load(Ordering::Relaxed),
            restarts: self.restarts.load(Ordering::Relaxed),
        }
    }
}

struct PortWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    restarts: u32,
}

impl PortWorker {
    fn spawn(cfg: &PortPoolConfig, restarts: u32) -> io::Result<Self> {
        let mut cmd = Command::new(&cfg.program);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        Ok(Self {
            child,
            stdin,
            stdout,
            restarts,
        })
    }

    fn terminate(&mut self) {
        let _ = self.stdin.take();
        let _ = self.stdout.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PortWorker {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn read_exact_deadline(fd: RawFd, buf: &mut [u8], deadline: Instant) -> Result<(), String> {
    let mut off = 0usize;
    while off < buf.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err("port_timeout".to_string());
        }
        let rem_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, i32::MAX as u128) as i32;
        let mut pfd = os::PollFd {
            fd,
            events: os::POLLIN,
            revents: 0,
        };
        let pr = unsafe { os::poll(&mut pfd as *mut os::PollFd, 1, rem_ms) };
        if pr < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("port_poll_error: {err}"));
        }
        if pr == 0 {
            return Err("port_timeout".to_string());
        }
        let n = unsafe { os::read(fd, buf[off..].as_mut_ptr() as *mut c_void, buf.len() - off) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("port_read_error: {err}"));
        }
        if n == 0 {
            return Err("port_eof".to_string());
        }
        off += n as usize;
    }
    Ok(())
}

fn map_lookup_str<'a>(
    entries: &'a [(DetachedValue, DetachedValue)],
    key: &str,
) -> Option<&'a DetachedValue> {
    entries.iter().find_map(|(k, v)| match k {
        DetachedValue::Str(s) if s == key => Some(v),
        DetachedValue::Imm(raw)
            if RedValue(*raw).as_symbol().and_then(symbol_name).as_deref() == Some(key) =>
        {
            Some(v)
        }
        _ => None,
    })
}

pub(crate) struct PortPool {
    cfg: PortPoolConfig,
    workers: Vec<Mutex<Option<PortWorker>>>,
    idle: Mutex<VecDeque<usize>>,
    cv: Condvar,
    shutdown: AtomicBool,
    metrics: AtomicPortMetrics,
}

impl PortPool {
    pub fn start(cfg: PortPoolConfig) -> io::Result<Arc<Self>> {
        let size = cfg.pool_size.clamp(1, 64);
        let mut cfg = cfg;
        cfg.pool_size = size;
        let mut workers = Vec::with_capacity(size);
        let mut idle = VecDeque::with_capacity(size);
        for i in 0..size {
            let w = PortWorker::spawn(&cfg, 0)?;
            workers.push(Mutex::new(Some(w)));
            idle.push_back(i);
        }
        Ok(Arc::new(Self {
            cfg,
            workers,
            idle: Mutex::new(idle),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
            metrics: AtomicPortMetrics::new(),
        }))
    }

    pub fn metrics(&self) -> PortMetrics {
        self.metrics.snapshot()
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        {
            let _g = self.idle.lock().unwrap();
            self.cv.notify_all();
        }
        for slot in &self.workers {
            if let Some(mut w) = slot.lock().unwrap().take() {
                w.terminate();
            }
        }
    }

    pub fn call(
        &self,
        op: &str,
        payload: &DetachedValue,
        timeout_ms: Option<u64>,
    ) -> Result<DetachedValue, String> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err("port_shutdown".to_string());
        }
        let eff_timeout = timeout_ms.unwrap_or(self.cfg.default_timeout_ms).max(1);
        let deadline = Instant::now() + Duration::from_millis(eff_timeout);

        let req_obj = DetachedValue::Map(vec![
            (
                DetachedValue::Str("op".to_string()),
                DetachedValue::Str(op.to_string()),
            ),
            (DetachedValue::Str("payload".to_string()), payload.clone()),
        ]);
        let req_json = json_generate_val(&req_obj)?;
        let req_bytes = req_json.as_bytes();
        if req_bytes.len() > MAX_PORT_FRAME {
            return Err("port request frame exceeds 16 MiB".to_string());
        }

        let worker_idx = {
            let mut q = self.idle.lock().unwrap();
            loop {
                if self.shutdown.load(Ordering::Acquire) {
                    return Err("port_shutdown".to_string());
                }
                if let Some(idx) = q.pop_front() {
                    break idx;
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    self.metrics.timeouts.fetch_add(1, Ordering::Relaxed);
                    return Err("port_pool_busy_timeout".to_string());
                }
                let (nq, wr) = self.cv.wait_timeout(q, rem).unwrap();
                q = nq;
                if wr.timed_out() && q.is_empty() {
                    self.metrics.timeouts.fetch_add(1, Ordering::Relaxed);
                    return Err("port_pool_busy_timeout".to_string());
                }
            }
        };

        struct ReturnGuard<'a> {
            pool: &'a PortPool,
            idx: usize,
        }
        impl Drop for ReturnGuard<'_> {
            fn drop(&mut self) {
                let mut q = self.pool.idle.lock().unwrap();
                q.push_back(self.idx);
                self.pool.cv.notify_one();
            }
        }
        let _guard = ReturnGuard {
            pool: self,
            idx: worker_idx,
        };

        self.metrics.calls.fetch_add(1, Ordering::Relaxed);

        let mut slot_guard = self.workers[worker_idx].lock().unwrap();
        let mut restarts_used = slot_guard.as_ref().map(|w| w.restarts).unwrap_or(0);
        if slot_guard.is_none() && !self.shutdown.load(Ordering::Acquire) {
            if self.cfg.max_restarts == 0 || restarts_used < self.cfg.max_restarts {
                let next_r = restarts_used.saturating_add(1);
                let w = PortWorker::spawn(&self.cfg, next_r)
                    .map_err(|e| format!("port_respawn_failed: {e}"))?;
                self.metrics.restarts.fetch_add(1, Ordering::Relaxed);
                *slot_guard = Some(w);
            } else {
                return Err("port_max_restarts_exceeded".to_string());
            }
        }

        let res = {
            let worker = slot_guard.as_mut().ok_or_else(|| "port_dead".to_string())?;
            Self::exchange_on_worker(worker, req_bytes, deadline)
        };

        match res {
            Ok(v) => Ok(v),
            Err(err) => {
                if err == "port_timeout" {
                    self.metrics.timeouts.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.metrics.crashes.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(mut dead_w) = slot_guard.take() {
                    restarts_used = dead_w.restarts;
                    dead_w.terminate();
                }
                if !self.shutdown.load(Ordering::Acquire)
                    && (self.cfg.max_restarts == 0 || restarts_used < self.cfg.max_restarts)
                {
                    if let Ok(fresh) = PortWorker::spawn(&self.cfg, restarts_used.saturating_add(1))
                    {
                        self.metrics.restarts.fetch_add(1, Ordering::Relaxed);
                        *slot_guard = Some(fresh);
                    }
                }
                Err(err)
            }
        }
    }

    fn exchange_on_worker(
        worker: &mut PortWorker,
        req_bytes: &[u8],
        deadline: Instant,
    ) -> Result<DetachedValue, String> {
        let stdin = worker
            .stdin
            .as_mut()
            .ok_or_else(|| "port_eof".to_string())?;
        let len_hdr = (req_bytes.len() as u32).to_le_bytes();
        stdin
            .write_all(&len_hdr)
            .and_then(|_| stdin.write_all(req_bytes))
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("port_write_error: {e}"))?;

        let stdout_fd = worker
            .stdout
            .as_ref()
            .ok_or_else(|| "port_eof".to_string())?
            .as_raw_fd();
        let mut hdr = [0u8; 4];
        read_exact_deadline(stdout_fd, &mut hdr, deadline)?;
        let resp_len = u32::from_le_bytes(hdr) as usize;
        if resp_len > MAX_PORT_FRAME {
            return Err("port_frame_too_large".to_string());
        }
        let mut body = vec![0u8; resp_len];
        read_exact_deadline(stdout_fd, &mut body, deadline)?;
        let text = String::from_utf8(body).map_err(|_| "port_invalid_utf8_response".to_string())?;
        let parsed = json_parse_str(&text)?;
        let DetachedValue::Map(entries) = parsed else {
            return Err("port_invalid_response_envelope".to_string());
        };
        let ok =
            matches!(map_lookup_str(&entries, "ok"), Some(DetachedValue::Imm(r)) if *r == RED_TRUE);
        if ok {
            Ok(map_lookup_str(&entries, "value")
                .cloned()
                .unwrap_or(DetachedValue::Imm(RED_NIL)))
        } else {
            let msg = map_lookup_str(&entries, "error")
                .map(|v| v.display_string())
                .unwrap_or_else(|| "port worker error".to_string());
            Err(msg)
        }
    }
}

impl Drop for PortPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) struct PortRegistry {
    pools: Mutex<HashMap<String, Arc<PortPool>>>,
}

impl PortRegistry {
    pub fn new() -> Self {
        Self {
            pools: Mutex::new(HashMap::new()),
        }
    }

    pub fn register(&self, cfg: PortPoolConfig) -> io::Result<()> {
        let name = cfg.name.clone();
        let pool = PortPool::start(cfg)?;
        let old = self.pools.lock().unwrap().insert(name, pool);
        if let Some(prev) = old {
            prev.shutdown();
        }
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Arc<PortPool>> {
        self.pools.lock().unwrap().get(name).cloned()
    }

    pub fn shutdown_all(&self) {
        let all: Vec<Arc<PortPool>> = {
            let mut g = self.pools.lock().unwrap();
            g.drain().map(|(_, p)| p).collect()
        };
        for p in all {
            p.shutdown();
        }
    }
}
