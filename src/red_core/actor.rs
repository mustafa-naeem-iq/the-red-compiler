use core::ffi::c_void;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::diagnostics::BacktraceFrame;
use crate::dispatch::{default_interpreter_trampoline, SlotFn, VmContext};
use crate::dist::{DistRuntime, NodeConfig};
use crate::engine::{CodeKvEngine, PaintOutcome};
use crate::hash::{SlotId, SlotKey};
use crate::io_reactor::{AcceptMode, IoMetrics, IoReactor, SocketId};
use crate::ir::IrFunction;
use crate::nif::{DirtyJob, DirtyJobKind, NifFn, NifKind, NifRegistry};
use crate::opt::inject_reductions;
use crate::port::{PortMetrics, PortPoolConfig, PortRegistry};
use crate::runtime_lifter::RuntimeCatalog;
use crate::slab::{CoatQuality, SlabManifest};
use crate::value::{
    intern_symbol, symbol_name, ActorHeap, DetachedValue, HeapError, HeapObject, RedValue,
    DEFAULT_MAX_ACTOR_OBJECTS, RED_FALSE, RED_NIL, RED_TRUE, RED_UNDEF,
};
use crate::yarv::{compile_yarv_with_runtime, parse_yarv_text};
use crate::zend::{compile_zend_with_runtime, parse_zend_text};

pub const ACTOR_HELPER_SELF_PID: u16 = 0;
pub const ACTOR_HELPER_SEND: u16 = 1;
pub const ACTOR_HELPER_SPAWN: u16 = 2;
pub const ACTOR_HELPER_HEAP_ALLOC: u16 = 3;
pub const ACTOR_HELPER_HEAP_LOAD: u16 = 4;
pub const ACTOR_HELPER_HEAP_STORE: u16 = 5;
pub const ACTOR_HELPER_CRASH: u16 = 6;
pub const ACTOR_HELPER_MRI_TO_ZEND: u16 = 7;
pub const ACTOR_HELPER_ZEND_TO_MRI: u16 = 8;
pub const ACTOR_HELPER_SEND_VAL: u16 = 9;
pub const ACTOR_HELPER_STR_FROM_SYM: u16 = 10;
pub const ACTOR_HELPER_STR_CONCAT: u16 = 11;
pub const ACTOR_HELPER_STR_PUSH: u16 = 12;
pub const ACTOR_HELPER_STR_LEN: u16 = 13;
pub const ACTOR_HELPER_STR_FREEZE: u16 = 14;
pub const ACTOR_HELPER_ARR_NEW: u16 = 15;
pub const ACTOR_HELPER_ARR_PUSH: u16 = 16;
pub const ACTOR_HELPER_ARR_GET: u16 = 17;
pub const ACTOR_HELPER_PUSH_ARG: u16 = 18;
pub const ACTOR_HELPER_ARR_SET: u16 = 19;
pub const ACTOR_HELPER_ARR_LEN: u16 = 20;
pub const ACTOR_HELPER_MAP_NEW: u16 = 21;
pub const ACTOR_HELPER_MAP_GET: u16 = 22;
pub const ACTOR_HELPER_MAP_SET: u16 = 23;
pub const ACTOR_HELPER_MAP_LEN: u16 = 24;
pub const ACTOR_HELPER_OBJ_NEW: u16 = 25;
pub const ACTOR_HELPER_OBJ_GET_FIELD: u16 = 26;
pub const ACTOR_HELPER_OBJ_SET_FIELD: u16 = 27;
pub const ACTOR_HELPER_VAL_EQ: u16 = 28;
pub const ACTOR_HELPER_TYPE_OF: u16 = 29;
pub const ACTOR_HELPER_PHP_TRUTHY: u16 = 30;
pub const ACTOR_HELPER_PHP_ADD: u16 = 31;
pub const ACTOR_HELPER_SEND_AFTER: u16 = 32;
pub const ACTOR_HELPER_TCP_WRITE: u16 = 33;
pub const ACTOR_HELPER_TCP_CLOSE: u16 = 34;
pub const ACTOR_HELPER_TCP_LISTEN: u16 = 35;
pub const ACTOR_HELPER_TCP_LOCAL_PORT: u16 = 36;
pub const ACTOR_HELPER_PUTS: u16 = 37;
pub const ACTOR_HELPER_TO_STR: u16 = 38;
pub const ACTOR_HELPER_STR_CONTAINS: u16 = 39;
pub const ACTOR_HELPER_LEN: u16 = 40;
pub const ACTOR_HELPER_PUSH: u16 = 41;
pub const ACTOR_HELPER_INDEX_GET: u16 = 42;
pub const ACTOR_HELPER_INDEX_SET: u16 = 43;
pub const ACTOR_HELPER_INT_DIV: u16 = 44;
pub const ACTOR_HELPER_INT_MOD: u16 = 45;
pub const ACTOR_HELPER_NIF_CALL_SYNC: u16 = 46;
pub const ACTOR_HELPER_NIF_CALL_ASYNC: u16 = 47;
pub const ACTOR_HELPER_REGISTER: u16 = 48;
pub const ACTOR_HELPER_WHEREIS: u16 = 49;
pub const ACTOR_HELPER_SPAWN_SUPERVISED: u16 = 50;
pub const ACTOR_HELPER_TCP_CONNECT: u16 = 51;
pub const ACTOR_HELPER_FLOAT_FROM_BITS: u16 = 52;
pub const ACTOR_HELPER_RUBY_ADD: u16 = 53;
pub const ACTOR_HELPER_RUBY_SUB: u16 = 54;
pub const ACTOR_HELPER_RUBY_MUL: u16 = 55;
pub const ACTOR_HELPER_RUBY_DIV: u16 = 56;
pub const ACTOR_HELPER_RUBY_LT: u16 = 57;
pub const ACTOR_HELPER_POP_ARG: u16 = 58;
pub const ACTOR_HELPER_OBJ_CLASS: u16 = 59;
pub const ACTOR_HELPER_RAISE: u16 = 60;
pub const ACTOR_HELPER_RESCUE_ENTER: u16 = 61;
pub const ACTOR_HELPER_RESCUE_EXIT: u16 = 62;
pub const ACTOR_HELPER_TAKE_EXC: u16 = 63;
pub const ACTOR_HELPER_HAS_EXC: u16 = 64;
pub const ACTOR_HELPER_STR_SPLIT: u16 = 65;
pub const ACTOR_HELPER_STR_STRIP: u16 = 66;
pub const ACTOR_HELPER_ARR_JOIN: u16 = 67;
pub const ACTOR_HELPER_STR_STARTS_WITH: u16 = 68;
pub const ACTOR_HELPER_STR_ENDS_WITH: u16 = 69;
pub const ACTOR_HELPER_STR_REPLACE: u16 = 70;
pub const ACTOR_HELPER_TO_I: u16 = 71;
pub const ACTOR_HELPER_TO_F: u16 = 72;
pub const ACTOR_HELPER_MAP_KEYS: u16 = 73;
pub const ACTOR_HELPER_MAP_VALUES: u16 = 74;
pub const ACTOR_HELPER_MAP_DELETE: u16 = 75;
pub const ACTOR_HELPER_EMPTY: u16 = 76;
pub const ACTOR_HELPER_HAS_KEY: u16 = 77;
pub const ACTOR_HELPER_LINK: u16 = 78;
pub const ACTOR_HELPER_TRAP_EXIT: u16 = 79;
pub const ACTOR_HELPER_PORT_CALL: u16 = 80;
pub const ACTOR_HELPER_PORT_CALL_ASYNC: u16 = 81;
pub const ACTOR_HELPER_TLS_LISTEN: u16 = 82;
pub const ACTOR_HELPER_CLOSURE_NEW: u16 = 83;
pub const ACTOR_HELPER_CLOSURE_ENV_GET: u16 = 84;
pub const ACTOR_HELPER_CLOSURE_CALL: u16 = 85;
pub const ACTOR_HELPER_BLOCK_PUSH: u16 = 86;
pub const ACTOR_HELPER_BLOCK_POP: u16 = 87;
pub const ACTOR_HELPER_BLOCK_CURRENT: u16 = 88;
pub const ACTOR_HELPER_RECV_TRY: u16 = 89;
pub const ACTOR_HELPER_CORO_SUSPEND: u16 = 90;
pub const ACTOR_HELPER_CORO_TAKE_FRAME: u16 = 91;
pub const ACTOR_HELPER_MONITOR: u16 = 92;
pub const ACTOR_HELPER_NODE_CONNECT: u16 = 93;
pub const ACTOR_HELPER_WHEREIS_REMOTE: u16 = 94;
pub const ACTOR_HELPER_NODE_SELF: u16 = 95;
pub const ACTOR_HELPER_NODES: u16 = 96;
pub const ACTOR_HELPER_OBJ_NEW_SIZED: u16 = 97;
pub const ACTOR_HELPER_OBJ_GET_SLOT: u16 = 98;
pub const ACTOR_HELPER_OBJ_SET_SLOT: u16 = 99;
pub const ACTOR_HELPER_RUBY_CLASS: u16 = 100;
pub const ACTOR_HELPER_IS_A: u16 = 101;
pub const ACTOR_HELPER_RANGE_NEW: u16 = 102;
pub const ACTOR_HELPER_RANGE_NEW_EXCL: u16 = 103;
pub const ACTOR_HELPER_RANGE_TO_A: u16 = 104;
pub const ACTOR_HELPER_INCLUDE: u16 = 105;
pub const ACTOR_HELPER_RANGE_BOUNDS: u16 = 106;
pub const ACTOR_HELPER_REGEX_NEW: u16 = 107;
pub const ACTOR_HELPER_REGEX_MATCH_INDEX: u16 = 108;
pub const ACTOR_HELPER_REGEX_MATCH: u16 = 109;
pub const ACTOR_HELPER_REGEX_MATCH_BOOL: u16 = 110;
pub const ACTOR_HELPER_REGEX_SCAN: u16 = 111;
pub const ACTOR_HELPER_REGEX_SUB: u16 = 112;
pub const ACTOR_HELPER_REGEX_GSUB: u16 = 113;
pub const ACTOR_HELPER_REGEX_SOURCE: u16 = 114;
pub const ACTOR_HELPER_ARG_COUNT: u16 = 115;
pub const ACTOR_HELPER_PUSH_ARGS_ARRAY: u16 = 116;
pub const ACTOR_HELPER_MAP_MERGE: u16 = 117;
pub const ACTOR_HELPER_ARR_EXTEND: u16 = 118;
pub const ACTOR_HELPER_ARR_SLICE: u16 = 119;
pub const ACTOR_HELPER_HTTP_PARSE_STREAM: u16 = 120;
pub const ACTOR_HELPER_HTTP_PARSE_REQUEST: u16 = 121;
pub const ACTOR_HELPER_MAP_NEW_DEFAULT: u16 = 122;
pub const ACTOR_HELPER_MAP_CLEAR: u16 = 123;
pub const ACTOR_HELPER_REGEX_QUOTE: u16 = 124;
pub const ACTOR_HELPER_STR_LJUST: u16 = 125;
pub const ACTOR_HELPER_OBJ_IVAR_DEFINED: u16 = 126;
pub const ACTOR_HELPER_BIT_SHL: u16 = 127;
pub const ACTOR_HELPER_BIT_SHR: u16 = 128;
pub const ACTOR_HELPER_MAP_ENTRY_KEY: u16 = 129;
pub const ACTOR_HELPER_MAP_ENTRY_VAL: u16 = 130;
pub const ACTOR_HELPER_DYNAMIC_SEND: u16 = 131;
pub const ACTOR_HELPER_DYNAMIC_RESPOND_TO: u16 = 132;
pub const ACTOR_HELPER_FRAME_PUSH: u16 = 133;
pub const ACTOR_HELPER_FRAME_POP: u16 = 134;
pub const ACTOR_HELPER_SET_LINE: u16 = 135;

const DIRTY_IO_WORKERS: usize = 2;

pub const ACTOR_ABORT_SENTINEL: i64 = i64::MIN + 0x24;
const MAX_ARG_STACK: usize = 256;
const MAX_BLOCK_STACK: usize = 256;
const MAX_PREEMPT_YIELD_DEPTH: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActorId(pub u64);

const NODE_SLOT_MASK: u64 = 0x03FF_FFFF;

impl ActorId {
    #[inline]
    pub const fn local(local_pid: u32) -> Self {
        Self(local_pid as u64)
    }

    #[inline]
    pub const fn remote(node_slot: u32, local_pid: u32) -> Self {
        Self((((node_slot as u64) & NODE_SLOT_MASK) << 32) | (local_pid as u64))
    }

    #[inline]
    pub const fn node_slot(self) -> u32 {
        ((self.0 >> 32) & NODE_SLOT_MASK) as u32
    }

    #[inline]
    pub const fn local_part(self) -> u32 {
        (self.0 & 0xFFFF_FFFF) as u32
    }

    #[inline]
    pub const fn is_remote(self) -> bool {
        self.node_slot() != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    Normal,
    Killed,
    ReductionLimit,
    NoConnection,
    Crashed(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MonitorEntry {
    watcher: ActorId,
    structured: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActorStatus {
    Waiting,
    WaitingReceive,
    Runnable,
    Running,
    Dead(ExitReason),
}

#[derive(Clone, Debug)]
enum ReceiveFilter {
    Any,
    Match(DetachedValue),
}

fn detached_values_match(a: &DetachedValue, b: &DetachedValue) -> bool {
    match (a, b) {
        (DetachedValue::Str(sa), DetachedValue::FrozenBin(bb)) => sa.as_bytes() == bb.as_ref(),
        (DetachedValue::FrozenBin(ba), DetachedValue::Str(sb)) => ba.as_ref() == sb.as_bytes(),
        (DetachedValue::FrozenBin(ba), DetachedValue::FrozenBin(bb)) => ba.as_ref() == bb.as_ref(),
        (DetachedValue::Imm(ra), DetachedValue::Float(fb)) => {
            RedValue(*ra).as_int().is_some_and(|ia| (ia as f64) == *fb)
        }
        (DetachedValue::Float(fa), DetachedValue::Imm(rb)) => {
            RedValue(*rb).as_int().is_some_and(|ib| *fa == (ib as f64))
        }
        (DetachedValue::Array(va), DetachedValue::Array(vb)) => {
            va.len() == vb.len()
                && va
                    .iter()
                    .zip(vb.iter())
                    .all(|(x, y)| detached_values_match(x, y))
        }
        (DetachedValue::Map(ma), DetachedValue::Map(mb))
        | (
            DetachedValue::MapWithDefault { entries: ma, .. },
            DetachedValue::MapWithDefault { entries: mb, .. },
        )
        | (DetachedValue::Map(ma), DetachedValue::MapWithDefault { entries: mb, .. })
        | (DetachedValue::MapWithDefault { entries: ma, .. }, DetachedValue::Map(mb)) => {
            ma.len() == mb.len()
                && ma.iter().all(|(ka, va)| {
                    mb.iter().any(|(kb, vb)| {
                        detached_values_match(ka, kb) && detached_values_match(va, vb)
                    })
                })
        }
        _ => a == b,
    }
}

impl ReceiveFilter {
    fn from_heap_val(heap: &ActorHeap, raw: i64) -> Result<Self, ()> {
        let rv = RedValue(raw);
        if rv.is_nil() {
            return Ok(Self::Any);
        }
        let detached = if let Some(f) = rv.as_flonum() {
            DetachedValue::Float(f)
        } else if rv.is_heap_handle() && heap.get(rv).is_some() {
            heap.detach(rv).map_err(|_| ())?
        } else {
            DetachedValue::Imm(raw)
        };
        Ok(Self::Match(detached))
    }

    fn matches(&self, payload: &DetachedValue) -> bool {
        match self {
            Self::Any => true,
            Self::Match(pat) => {
                if detached_values_match(pat, payload) {
                    return true;
                }
                if let DetachedValue::Array(items) = payload {
                    if let Some(first) = items.first() {
                        return detached_values_match(pat, first);
                    }
                }
                false
            }
        }
    }
}

struct CoroWait {
    frame: RedValue,
    filter: ReceiveFilter,
    wait_seq: u64,
    has_timeout_token: bool,
}

struct SuspendRequest {
    frame: RedValue,
    filter: ReceiveFilter,
    timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActorMessage {
    pub from: ActorId,
    pub payload: DetachedValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SupervisorPolicy {
    pub restart_slot: SlotId,
    pub init_state: i64,
    pub max_restarts: u32,
    pub restarts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SupervisorGroupId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartStrategy {
    OneForOne,
    OneForAll,
    RestForOne,
}

const DEFAULT_MAX_MAILBOX_SIZE: usize = 10_000;

struct SupervisorGroup {
    strategy: RestartStrategy,
    children: Vec<(ActorId, SlotId, i64)>,
    max_restarts: u32,
    restarts: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActorMetrics {
    pub spawned: u64,
    pub messages_sent: u64,
    pub messages_processed: u64,
    pub preemptions: u64,
    pub crashes: u64,
    pub supervisor_restarts: u64,
    pub nif_sync_calls: u64,
    pub nif_async_calls: u64,
    pub mailbox_drops: u64,
    pub gc_collections: u64,
    pub gc_objects_reclaimed: u64,
}

/// Metadata captured on actor crash (stored inside `ActorCold`, 0 B on idle actors).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorCrashInfo {
    pub code: i64,
    pub kind: String,
    pub message: String,
    pub backtrace: Vec<BacktraceFrame>,
}

/// Target descriptor for O(1) dynamic `__send__` / `respond_to?` dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchTarget {
    pub slot: SlotId,
    pub num_params: u16,
    pub has_rest: bool,
    pub kw_param_syms: Vec<u32>,
    pub has_kw_rest: bool,
}

/// Debug source metadata registered per compiled slot for runtime backtraces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotDebugInfo {
    pub file: String,
    pub name: String,
    pub def_line: usize,
    pub source_lines: Vec<String>,
}

struct ActorCold {
    monitors: Vec<MonitorEntry>,
    links: HashSet<ActorId>,
    supervisor: Option<SupervisorPolicy>,
    sup_group: Option<SupervisorGroupId>,
    coro_wait: Option<CoroWait>,
    pending_resume: Option<(RedValue, ActorMessage)>,
    last_crash: Option<ActorCrashInfo>,
}

impl ActorCold {
    fn new() -> Self {
        Self {
            monitors: Vec::new(),
            links: HashSet::new(),
            supervisor: None,
            sup_group: None,
            coro_wait: None,
            pending_resume: None,
            last_crash: None,
        }
    }
}

struct Actor {
    slot_id: SlotId,
    state: i64,
    heap: ActorHeap,
    gc_threshold: usize,
    mailbox: VecDeque<ActorMessage>,
    max_mailbox_size: usize,
    status: ActorStatus,
    killed: Arc<AtomicBool>,
    max_total_reductions: Option<u64>,
    used_reductions: u64,
    trap_exit: bool,
    wait_seq: u64,
    cold: Option<Box<ActorCold>>,
}

impl Actor {
    #[inline]
    fn cold_mut(&mut self) -> &mut ActorCold {
        self.cold.get_or_insert_with(|| Box::new(ActorCold::new()))
    }

    #[inline]
    fn take_monitors(&mut self) -> Vec<MonitorEntry> {
        self.cold
            .as_mut()
            .map(|c| std::mem::take(&mut c.monitors))
            .unwrap_or_default()
    }

    #[inline]
    fn take_monitors_and_links(&mut self) -> (Vec<MonitorEntry>, HashSet<ActorId>) {
        if let Some(c) = self.cold.as_mut() {
            (std::mem::take(&mut c.monitors), std::mem::take(&mut c.links))
        } else {
            (Vec::new(), HashSet::new())
        }
    }

    #[inline]
    fn clear_coro_state(&mut self) -> bool {
        if let Some(c) = self.cold.as_mut() {
            let release = c.coro_wait.take().is_some_and(|w| w.has_timeout_token);
            c.pending_resume = None;
            release
        } else {
            false
        }
    }
}

const ACTOR_TABLE_SHARDS: usize = 64;

struct ActorTable {
    shards: [Mutex<HashMap<ActorId, Arc<Mutex<Actor>>>>; ACTOR_TABLE_SHARDS],
    live_count: AtomicUsize,
}

impl ActorTable {
    fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(HashMap::new())),
            live_count: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn shard_idx(pid: ActorId) -> usize {
        (pid.0 as usize) & (ACTOR_TABLE_SHARDS - 1)
    }

    fn insert(&self, pid: ActorId, actor: Arc<Mutex<Actor>>) {
        let prev = self.shards[Self::shard_idx(pid)]
            .lock()
            .unwrap()
            .insert(pid, actor);
        if prev.is_none() {
            self.live_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn get(&self, pid: ActorId) -> Option<Arc<Mutex<Actor>>> {
        self.shards[Self::shard_idx(pid)]
            .lock()
            .unwrap()
            .get(&pid)
            .cloned()
    }

    #[allow(dead_code)]
    fn remove(&self, pid: ActorId) -> Option<Arc<Mutex<Actor>>> {
        let prev = self.shards[Self::shard_idx(pid)]
            .lock()
            .unwrap()
            .remove(&pid);
        if prev.is_some() {
            self.live_count.fetch_sub(1, Ordering::Relaxed);
        }
        prev
    }

    #[inline]
    fn len(&self) -> usize {
        self.live_count.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    fn all_actors(&self) -> Vec<(ActorId, Arc<Mutex<Actor>>)> {
        let mut out = Vec::new();
        for shard in &self.shards {
            let map = shard.lock().unwrap();
            out.extend(map.iter().map(|(&id, arc)| (id, Arc::clone(arc))));
        }
        out
    }
}

thread_local! {
    static WORKER_IDX: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

struct RunQueues {
    local: Vec<Mutex<VecDeque<ActorId>>>,
    worker_count: usize,
    park_mu: Mutex<()>,
    park_cv: Condvar,
    sleeping_workers: AtomicUsize,
}

impl RunQueues {
    fn new(worker_count: usize) -> Self {
        let count = worker_count.max(1);
        let local = (0..count).map(|_| Mutex::new(VecDeque::new())).collect();
        Self {
            local,
            worker_count: count,
            park_mu: Mutex::new(()),
            park_cv: Condvar::new(),
            sleeping_workers: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn push(&self, pid: ActorId) {
        let target = WORKER_IDX
            .with(|c| c.get())
            .unwrap_or_else(|| (pid.0 as usize) % self.worker_count);
        {
            let mut q = self.local[target].lock().unwrap();
            q.push_back(pid);
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        if self.sleeping_workers.load(Ordering::SeqCst) > 0 {
            let _g = self.park_mu.lock().unwrap();
            self.park_cv.notify_one();
        }
    }

    #[inline]
    fn try_steal(&self, my_idx: usize) -> Option<ActorId> {
        for off in 1..self.worker_count {
            let idx = (my_idx + off) % self.worker_count;
            if let Ok(mut q) = self.local[idx].try_lock() {
                if let Some(pid) = q.pop_back() {
                    return Some(pid);
                }
            }
        }
        None
    }

    fn steal_blocking(&self, my_idx: usize) -> Option<ActorId> {
        if let Some(pid) = self.try_steal(my_idx) {
            return Some(pid);
        }
        for off in 1..self.worker_count {
            let idx = (my_idx + off) % self.worker_count;
            let mut q = self.local[idx].lock().unwrap();
            if let Some(pid) = q.pop_back() {
                return Some(pid);
            }
        }
        None
    }

    fn scan_all_blocking(&self, my_idx: usize) -> Option<ActorId> {
        if let Some(pid) = self.local[my_idx].lock().unwrap().pop_front() {
            return Some(pid);
        }
        for off in 1..self.worker_count {
            let idx = (my_idx + off) % self.worker_count;
            if let Some(pid) = self.local[idx].lock().unwrap().pop_back() {
                return Some(pid);
            }
        }
        None
    }

    #[inline]
    fn try_pop(&self, my_idx: usize) -> Option<ActorId> {
        if let Some(pid) = self.local[my_idx].lock().unwrap().pop_front() {
            return Some(pid);
        }
        self.try_steal(my_idx)
    }

    fn pop_or_park(&self, my_idx: usize, shutdown: &AtomicBool) -> Option<ActorId> {
        loop {
            if let Some(pid) = self.local[my_idx].lock().unwrap().pop_front() {
                return Some(pid);
            }
            if let Some(pid) = self.steal_blocking(my_idx) {
                return Some(pid);
            }
            if shutdown.load(Ordering::SeqCst) {
                return None;
            }
            let mut guard = self.park_mu.lock().unwrap();
            loop {
                if shutdown.load(Ordering::SeqCst) {
                    return None;
                }
                self.sleeping_workers.fetch_add(1, Ordering::SeqCst);
                if shutdown.load(Ordering::SeqCst) {
                    self.sleeping_workers.fetch_sub(1, Ordering::SeqCst);
                    return None;
                }
                if let Some(pid) = self.scan_all_blocking(my_idx) {
                    self.sleeping_workers.fetch_sub(1, Ordering::SeqCst);
                    return Some(pid);
                }
                guard = self.park_cv.wait(guard).unwrap();
                self.sleeping_workers.fetch_sub(1, Ordering::SeqCst);
                if let Some(pid) = self.scan_all_blocking(my_idx) {
                    return Some(pid);
                }
            }
        }
    }

    fn notify_all(&self) {
        let _g = self.park_mu.lock().unwrap();
        self.park_cv.notify_all();
    }
}

struct AtomicActorMetrics {
    spawned: AtomicU64,
    messages_sent: AtomicU64,
    messages_processed: AtomicU64,
    preemptions: AtomicU64,
    crashes: AtomicU64,
    supervisor_restarts: AtomicU64,
    nif_sync_calls: AtomicU64,
    nif_async_calls: AtomicU64,
    mailbox_drops: AtomicU64,
    gc_collections: AtomicU64,
    gc_objects_reclaimed: AtomicU64,
}

impl AtomicActorMetrics {
    fn new() -> Self {
        Self {
            spawned: AtomicU64::new(0),
            messages_sent: AtomicU64::new(0),
            messages_processed: AtomicU64::new(0),
            preemptions: AtomicU64::new(0),
            crashes: AtomicU64::new(0),
            supervisor_restarts: AtomicU64::new(0),
            nif_sync_calls: AtomicU64::new(0),
            nif_async_calls: AtomicU64::new(0),
            mailbox_drops: AtomicU64::new(0),
            gc_collections: AtomicU64::new(0),
            gc_objects_reclaimed: AtomicU64::new(0),
        }
    }

    fn snapshot(&self) -> ActorMetrics {
        ActorMetrics {
            spawned: self.spawned.load(Ordering::Relaxed),
            messages_sent: self.messages_sent.load(Ordering::Relaxed),
            messages_processed: self.messages_processed.load(Ordering::Relaxed),
            preemptions: self.preemptions.load(Ordering::Relaxed),
            crashes: self.crashes.load(Ordering::Relaxed),
            supervisor_restarts: self.supervisor_restarts.load(Ordering::Relaxed),
            nif_sync_calls: self.nif_sync_calls.load(Ordering::Relaxed),
            nif_async_calls: self.nif_async_calls.load(Ordering::Relaxed),
            mailbox_drops: self.mailbox_drops.load(Ordering::Relaxed),
            gc_collections: self.gc_collections.load(Ordering::Relaxed),
            gc_objects_reclaimed: self.gc_objects_reclaimed.load(Ordering::Relaxed),
        }
    }
}

struct ActorExecCtx<'a> {
    system: &'a ActorSystemInner,
    pid: ActorId,
    heap: ActorHeap,
    arg_stack: Vec<i64>,
    block_stack: Vec<i64>,
    killed: Arc<AtomicBool>,
    max_total_reductions: Option<u64>,
    used_reductions: u64,
    crashed: Option<ExitReason>,
    crash_info: Option<ActorCrashInfo>,
    call_stack: Vec<(u32, u32)>,
    current_slot: SlotId,
    current_line: u32,
    dispatch_snapshot: Arc<HashMap<(u32, u32), DispatchTarget>>,
    slot_debug_snapshot: Arc<HashMap<SlotId, SlotDebugInfo>>,
    yield_depth: u8,
    rescue_depth: u32,
    exception_pending: Option<RedValue>,
    resume_frame: Option<RedValue>,
    suspended: Option<SuspendRequest>,
}

static MRI_CATALOG: OnceLock<RuntimeCatalog> = OnceLock::new();
static ZEND_CATALOG: OnceLock<RuntimeCatalog> = OnceLock::new();

fn mri_catalog() -> Result<&'static RuntimeCatalog, String> {
    if let Some(c) = MRI_CATALOG.get() {
        return Ok(c);
    }
    let built = RuntimeCatalog::mri_builtin().map_err(|e| format!("{e:?}"))?;
    let _ = MRI_CATALOG.set(built);
    Ok(MRI_CATALOG.get().unwrap())
}

fn zend_catalog() -> Result<&'static RuntimeCatalog, String> {
    if let Some(c) = ZEND_CATALOG.get() {
        return Ok(c);
    }
    let built = RuntimeCatalog::zend_builtin().map_err(|e| format!("{e:?}"))?;
    let _ = ZEND_CATALOG.set(built);
    Ok(ZEND_CATALOG.get().unwrap())
}

#[inline(always)]
unsafe fn exec_ctx<'a>(ctx: *mut VmContext) -> &'a mut ActorExecCtx<'a> {
    &mut *((*ctx).runtime_data as *mut ActorExecCtx<'a>)
}

fn build_backtrace(e: &ActorExecCtx) -> Vec<BacktraceFrame> {
    let mut frames = Vec::with_capacity(e.call_stack.len() + 1);
    let resolve = |slot_id: SlotId, line: u32| -> BacktraceFrame {
        if let Some(info) = e.slot_debug_snapshot.get(&slot_id) {
            BacktraceFrame {
                name: info.name.clone(),
                file: info.file.clone(),
                line: if line > 0 {
                    line as usize
                } else {
                    info.def_line
                },
            }
        } else {
            BacktraceFrame {
                name: format!("<slot {slot_id}>"),
                file: "<unknown>".to_string(),
                line: line as usize,
            }
        }
    };
    if e.call_stack.is_empty() {
        frames.push(resolve(e.current_slot, e.current_line));
    } else {
        let mut iter = e.call_stack.iter().rev();
        if let Some(&(top_slot, top_line)) = iter.next() {
            let line = if e.current_line > 0 {
                e.current_line
            } else {
                top_line
            };
            frames.push(resolve(top_slot, line));
        }
        for &(slot_id, line) in iter {
            frames.push(resolve(slot_id, line));
        }
    }
    frames
}

#[inline(always)]
unsafe fn fail_actor(ctx: *mut VmContext, e: &mut ActorExecCtx, code: i64) -> i64 {
    e.crashed = Some(ExitReason::Crashed(code));
    (*ctx).reductions = 0;
    ACTOR_ABORT_SENTINEL
}

#[inline(always)]
unsafe fn fail_actor_with_info(
    ctx: *mut VmContext,
    e: &mut ActorExecCtx,
    code: i64,
    kind: &str,
    message: String,
) -> i64 {
    if e.crash_info.is_none() {
        e.crash_info = Some(ActorCrashInfo {
            code,
            kind: kind.to_string(),
            message,
            backtrace: build_backtrace(e),
        });
    }
    fail_actor(ctx, e, code)
}

#[inline(always)]
unsafe fn fail_actor_oom(ctx: *mut VmContext, e: &mut ActorExecCtx) -> i64 {
    let msg = format!(
        "actor heap limit exceeded ({} / {} objects)",
        e.heap.object_count(),
        e.heap.max_objects()
    );
    fail_actor_with_info(ctx, e, -3, "HeapLimitExceeded", msg)
}

#[inline(always)]
unsafe fn fail_heap_err(
    ctx: *mut VmContext,
    e: &mut ActorExecCtx,
    err: HeapError,
    fallback_code: i64,
) -> i64 {
    if err == HeapError::OutOfMemory {
        fail_actor_oom(ctx, e)
    } else {
        fail_actor(ctx, e, fallback_code)
    }
}

fn decode_sym_or_id(raw: i64) -> u32 {
    RedValue(raw).as_symbol().unwrap_or(raw as u32)
}

fn decode_actor_id(raw: i64) -> Option<ActorId> {
    if let Some(p) = RedValue(raw).as_pid() {
        (p > 0).then_some(ActorId(p))
    } else if raw > 0 {
        Some(ActorId(raw as u64))
    } else {
        None
    }
}

fn detach_value_for_send(e: &ActorExecCtx, val: i64) -> Result<DetachedValue, ()> {
    let rv = RedValue(val);
    if let Some(f) = rv.as_flonum() {
        Ok(DetachedValue::Float(f))
    } else if rv.is_heap_handle() && e.heap.get(rv).is_some() {
        e.heap.detach(rv).map_err(|_| ())
    } else {
        Ok(DetachedValue::Imm(val))
    }
}

unsafe extern "C" fn helper_self_pid(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    exec_ctx(ctx).pid.0 as i64
}

unsafe extern "C" fn helper_send(ctx: *mut VmContext, target_pid: i64, value: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(target) = decode_actor_id(target_pid) else {
        return 0;
    };
    let Ok(payload) = detach_value_for_send(e, value) else {
        let _ = fail_actor(ctx, e, -3);
        return 0;
    };
    if e.system.send_detached(e.pid, target, payload) {
        1
    } else {
        0
    }
}

unsafe extern "C" fn helper_spawn(ctx: *mut VmContext, slot_id: i64, init_state: i64) -> i64 {
    let e = exec_ctx(ctx);
    if slot_id < 0 || slot_id > u32::MAX as i64 {
        return 0;
    }
    e.system.spawn(slot_id as SlotId, init_state).0 as i64
}

unsafe extern "C" fn helper_heap_alloc(ctx: *mut VmContext, words: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if words < 0 {
        return -1;
    }
    e.heap
        .alloc_words(words as usize)
        .map(|o| o as i64)
        .unwrap_or(-1)
}

unsafe extern "C" fn helper_heap_load(ctx: *mut VmContext, offset: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if offset < 0 {
        let _ = fail_actor(ctx, e, -2);
        return 0;
    }
    match e.heap.load_word(offset as usize) {
        Some(v) => v,
        None => {
            let _ = fail_actor(ctx, e, -2);
            0
        }
    }
}

unsafe extern "C" fn helper_heap_store(ctx: *mut VmContext, offset: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    if offset < 0 {
        let _ = fail_actor(ctx, e, -2);
        return 0;
    }
    match e.heap.store_word(offset as usize, val) {
        Some(v) => v,
        None => {
            let _ = fail_actor(ctx, e, -2);
            0
        }
    }
}

unsafe extern "C" fn helper_crash(ctx: *mut VmContext, reason: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    fail_actor(ctx, e, reason)
}

unsafe extern "C" fn helper_mri_to_zend(_ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let n = v >> 1;
    (((n as u64) << 4) | 4) as i64
}

unsafe extern "C" fn helper_zend_to_mri(_ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let n = v >> 4;
    (((n as u64) << 1) | 1) as i64
}

unsafe extern "C" fn helper_str_from_sym(ctx: *mut VmContext, sym_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sym_id = decode_sym_or_id(sym_raw);
    let Some(name) = symbol_name(sym_id) else {
        return fail_actor(ctx, e, -4);
    };
    e.heap
        .alloc_str(name)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_str_concat(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_concat(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_str_push(ctx: *mut VmContext, target: i64, suffix: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_push(RedValue(target), RedValue(suffix))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -5))
}

unsafe extern "C" fn helper_str_len(ctx: *mut VmContext, target: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_len(RedValue(target))
        .map(|len| RedValue::from_int(len as i64).0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_str_freeze(ctx: *mut VmContext, target: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_freeze(RedValue(target))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_arr_new(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .alloc_array(Vec::new())
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -6))
}

unsafe extern "C" fn helper_arr_push(ctx: *mut VmContext, arr: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .arr_push(RedValue(arr), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -6))
}

unsafe extern "C" fn helper_arr_get(ctx: *mut VmContext, arr: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -6);
    };
    e.heap
        .arr_get(RedValue(arr), idx)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_push_arg(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if e.arg_stack.len() >= MAX_ARG_STACK {
        return fail_actor(ctx, e, -7);
    }
    e.arg_stack.push(val);
    0
}

unsafe extern "C" fn helper_arr_set(ctx: *mut VmContext, arr: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -6);
    };
    e.heap
        .arr_set(RedValue(arr), idx, RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_arr_len(ctx: *mut VmContext, arr: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .arr_len(RedValue(arr))
        .map(|len| RedValue::from_int(len as i64).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_map_new(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .alloc_map(Vec::new())
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_get(ctx: *mut VmContext, map: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_get(RedValue(map), RedValue(key))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_map_set(ctx: *mut VmContext, map: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .map_set(RedValue(map), RedValue(key), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_map_len(ctx: *mut VmContext, map: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_len(RedValue(map))
        .map(|len| RedValue::from_int(len as i64).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_obj_new(ctx: *mut VmContext, class_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let class_id = decode_sym_or_id(class_raw);
    e.heap
        .alloc_object(class_id)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -9))
}

unsafe extern "C" fn helper_obj_get_field(ctx: *mut VmContext, obj: i64, field_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let field_id = decode_sym_or_id(field_raw);
    e.heap
        .obj_get_field(RedValue(obj), field_id)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_set_field(ctx: *mut VmContext, obj: i64, field_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let field_id = decode_sym_or_id(field_raw);
    e.heap
        .obj_set_field(RedValue(obj), field_id, RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_new_sized(
    ctx: *mut VmContext,
    class_raw: i64,
    shape_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let class_id = decode_sym_or_id(class_raw);
    let Some(shape_i) = RedValue(shape_raw).as_int() else {
        return fail_actor(ctx, e, -9);
    };
    if shape_i < 0 || shape_i > u32::MAX as i64 {
        return fail_actor(ctx, e, -9);
    }
    e.heap
        .alloc_object_with_shape(class_id, shape_i as u32)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_get_slot(ctx: *mut VmContext, obj: i64, slot_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(slot_idx) = RedValue(slot_raw).as_int() else {
        return fail_actor(ctx, e, -9);
    };
    if slot_idx < 0 {
        return fail_actor(ctx, e, -9);
    }
    e.heap
        .obj_get_slot(RedValue(obj), slot_idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_set_slot(ctx: *mut VmContext, obj: i64, slot_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(slot_idx) = RedValue(slot_raw).as_int() else {
        return fail_actor(ctx, e, -9);
    };
    if slot_idx < 0 {
        return fail_actor(ctx, e, -9);
    }
    e.heap
        .obj_set_slot(RedValue(obj), slot_idx as usize, RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_ruby_class(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let cls_sym = e.heap.ruby_class_sym(RedValue(val));
    RedValue::from_symbol(cls_sym).0
}

unsafe extern "C" fn helper_is_a(ctx: *mut VmContext, val: i64, target_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let target_sym = decode_sym_or_id(target_raw);
    RedValue::from_bool(e.heap.is_a(RedValue(val), target_sym)).0
}

unsafe extern "C" fn helper_range_new_common(
    ctx: *mut VmContext,
    start_raw: i64,
    end_raw: i64,
    exclusive: bool,
) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(start), Some(end)) = (RedValue(start_raw).as_int(), RedValue(end_raw).as_int())
    else {
        return fail_actor(ctx, e, -12);
    };
    e.heap
        .alloc_range(start, end, exclusive)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_range_new(ctx: *mut VmContext, start_raw: i64, end_raw: i64) -> i64 {
    helper_range_new_common(ctx, start_raw, end_raw, false)
}

unsafe extern "C" fn helper_range_new_excl(
    ctx: *mut VmContext,
    start_raw: i64,
    end_raw: i64,
) -> i64 {
    helper_range_new_common(ctx, start_raw, end_raw, true)
}

unsafe extern "C" fn helper_range_to_a(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .range_to_a(RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_include(ctx: *mut VmContext, recv: i64, item: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_include(RedValue(recv), RedValue(item))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_range_bounds(ctx: *mut VmContext, val: i64, kind_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(kind) = RedValue(kind_raw).as_int() else {
        return fail_actor(ctx, e, -12);
    };
    e.heap
        .range_bounds(RedValue(val), kind)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_new(ctx: *mut VmContext, pat_raw: i64, flags_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(pat) = e.heap.str_bytes(RedValue(pat_raw)).map(|s| s.to_string()) else {
        return fail_actor(ctx, e, -4);
    };
    let flags = RedValue(flags_raw).as_int().unwrap_or(0) as u8;
    e.heap
        .alloc_regex(pat, flags)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| {
            if e.rescue_depth > 0 {
                if let Ok(msg) = e.heap.alloc_str("RegexpError: invalid regular expression") {
                    e.exception_pending = Some(msg);
                    return RED_UNDEF;
                }
            }
            fail_actor(ctx, e, -12)
        })
}

unsafe extern "C" fn helper_regex_match_index(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_match_index(RedValue(lhs), RedValue(rhs))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_match(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_match_array(RedValue(lhs), RedValue(rhs))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_match_bool(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_match_bool(RedValue(lhs), RedValue(rhs))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_scan(ctx: *mut VmContext, s_raw: i64, re_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_scan(RedValue(s_raw), RedValue(re_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_sub(ctx: *mut VmContext, s_raw: i64, pat_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(rep_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .regex_or_str_sub(RedValue(s_raw), RedValue(pat_raw), RedValue(rep_raw), false)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_regex_gsub(ctx: *mut VmContext, s_raw: i64, pat_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(rep_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .regex_or_str_sub(RedValue(s_raw), RedValue(pat_raw), RedValue(rep_raw), true)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_regex_source(ctx: *mut VmContext, re_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_source(RedValue(re_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_arg_count(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_int(e.arg_stack.len() as i64).0
}

unsafe extern "C" fn helper_push_args_array(ctx: *mut VmContext, arr_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(items) = e.heap.array_items_cloned(RedValue(arr_raw)) else {
        return fail_actor(ctx, e, -6);
    };
    if e.arg_stack.len() + items.len() > MAX_ARG_STACK {
        return fail_actor(ctx, e, -7);
    }
    let count = items.len();
    for item in items.into_iter().rev() {
        e.arg_stack.push(item.0);
    }
    RedValue::from_int(count as i64).0
}

unsafe extern "C" fn helper_map_merge(ctx: *mut VmContext, dst_raw: i64, src_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_merge_into(RedValue(dst_raw), RedValue(src_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_arr_extend(ctx: *mut VmContext, dst_raw: i64, src_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let items = if let Ok(v) = e.heap.array_items_cloned(RedValue(src_raw)) {
        v
    } else if let Ok(arr) = e.heap.range_to_a(RedValue(src_raw)) {
        match e.heap.array_items_cloned(arr) {
            Ok(v) => v,
            Err(_) => return fail_actor(ctx, e, -6),
        }
    } else {
        vec![RedValue(src_raw)]
    };
    for item in items {
        if e.heap.arr_push(RedValue(dst_raw), item).is_err() {
            return fail_actor(ctx, e, -6);
        }
    }
    dst_raw
}

unsafe extern "C" fn helper_arr_slice(ctx: *mut VmContext, arr_raw: i64, start_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let end_opt_raw = e.arg_stack.pop().unwrap_or(RED_NIL);
    let Ok(items) = e.heap.array_items_cloned(RedValue(arr_raw)) else {
        return fail_actor(ctx, e, -6);
    };
    let len = items.len() as i64;
    let mut start = RedValue(start_raw).as_int().unwrap_or(0);
    if start < 0 {
        start = (len + start).max(0);
    }
    let end = if end_opt_raw == RED_NIL {
        len
    } else {
        let mut ev = RedValue(end_opt_raw).as_int().unwrap_or(len);
        if ev < 0 {
            ev = (len + ev).max(0);
        }
        ev.min(len)
    };
    let s = start.clamp(0, len) as usize;
    let en = end.clamp(s as i64, len) as usize;
    let slice = items[s..en].to_vec();
    e.heap
        .alloc_array(slice)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_val_eq(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_bool(e.heap.values_equal(RedValue(a), RedValue(b))).0
}

unsafe extern "C" fn helper_type_of(ctx: *mut VmContext, a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_int(e.heap.type_of(RedValue(a))).0
}

unsafe extern "C" fn helper_php_truthy(ctx: *mut VmContext, a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_bool(e.heap.php_is_truthy(RedValue(a))).0
}

unsafe extern "C" fn helper_php_add(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .php_add(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -10))
}

unsafe extern "C" fn helper_send_after(
    ctx: *mut VmContext,
    delay_ms_raw: i64,
    target_pid: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(delay_ms) = RedValue(delay_ms_raw).as_int() else {
        return RED_FALSE;
    };
    if delay_ms < 0 {
        return RED_FALSE;
    }
    let Some(target) = decode_actor_id(target_pid) else {
        return RED_FALSE;
    };
    let Ok(payload) = detach_value_for_send(e, val) else {
        let _ = fail_actor(ctx, e, -3);
        return RED_FALSE;
    };
    e.system.send_after_detached(
        e.pid,
        target,
        Duration::from_millis(delay_ms as u64),
        payload,
    );
    RED_TRUE
}

unsafe extern "C" fn helper_tcp_write(ctx: *mut VmContext, sock_raw: i64, data_val: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(sock_num) = RedValue(sock_raw).as_int() else {
        return RedValue::from_int(-1).0;
    };
    if sock_num <= 0 {
        return RedValue::from_int(-1).0;
    }
    let Ok(bytes) = e.heap.str_raw_bytes(RedValue(data_val)) else {
        return fail_actor(ctx, e, -12);
    };
    match e.system.tcp_write(SocketId(sock_num as u64), bytes) {
        Ok(n) => RedValue::from_int(n as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_tcp_close(ctx: *mut VmContext, sock_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(sock_num) = RedValue(sock_raw).as_int() else {
        return RED_FALSE;
    };
    if sock_num <= 0 {
        return RED_FALSE;
    }
    RedValue::from_bool(e.system.tcp_close(SocketId(sock_num as u64))).0
}

unsafe extern "C" fn helper_tcp_listen(
    ctx: *mut VmContext,
    port_raw: i64,
    handler_slot_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(port), Some(slot)) = (
        RedValue(port_raw).as_int(),
        RedValue(handler_slot_raw).as_int(),
    ) else {
        return RedValue::from_int(-1).0;
    };
    if !(0..=65535).contains(&port) || slot < 0 || slot > u32::MAX as i64 {
        return RedValue::from_int(-1).0;
    }
    let addr = format!("127.0.0.1:{port}");
    match e.system.tcp_listen_spawn(&addr, slot as SlotId) {
        Ok((sock_id, _)) => RedValue::from_int(sock_id.0 as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_tcp_local_port(ctx: *mut VmContext, sock_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(sock_num) = RedValue(sock_raw).as_int() else {
        return RED_NIL;
    };
    if sock_num <= 0 {
        return RED_NIL;
    }
    match e.system.tcp_local_addr(SocketId(sock_num as u64)) {
        Some(addr) => RedValue::from_int(addr.port() as i64).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_puts(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let line = e.heap.format_value(RedValue(val));
    e.system.record_output(line);
    RED_NIL
}

unsafe extern "C" fn helper_to_str(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let text = e.heap.format_value(RedValue(val));
    e.heap
        .alloc_str(text)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_contains(ctx: *mut VmContext, haystack: i64, needle: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_contains(RedValue(haystack), RedValue(needle))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_len(ctx: *mut VmContext, target: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_len(RedValue(target))
        .map(|n| RedValue::from_int(n as i64).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_push(ctx: *mut VmContext, target: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .push_item(RedValue(target), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_index_get(ctx: *mut VmContext, target: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    let tv = RedValue(target);
    let kv = RedValue(key);
    if matches!(
        e.heap.get(tv),
        Some(HeapObject::Str(_) | HeapObject::FrozenBin(_))
    ) {
        return e
            .heap
            .str_slice_by_key(tv, kv)
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -6));
    }
    e.heap
        .index_get(tv, kv)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_index_set(ctx: *mut VmContext, target: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .index_set(RedValue(target), RedValue(key), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_int_div(ctx: *mut VmContext, a_raw: i64, b_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(a), Some(b)) = (RedValue(a_raw).as_int(), RedValue(b_raw).as_int()) else {
        return fail_actor(ctx, e, -11);
    };
    if b == 0 {
        return fail_actor(ctx, e, -11);
    }
    RedValue::from_int(a.wrapping_div(b)).0
}

unsafe extern "C" fn helper_int_mod(ctx: *mut VmContext, a_raw: i64, b_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(a), Some(b)) = (RedValue(a_raw).as_int(), RedValue(b_raw).as_int()) else {
        return fail_actor(ctx, e, -11);
    };
    if b == 0 {
        return fail_actor(ctx, e, -11);
    }
    RedValue::from_int(a.wrapping_rem(b)).0
}

fn extract_nif_name(e: &ActorExecCtx, val: i64) -> Option<String> {
    let rv = RedValue(val);
    if let Some(sym_id) = rv.as_symbol() {
        return symbol_name(sym_id);
    }
    e.heap.str_bytes(rv).ok().map(|s| s.to_string())
}

fn detach_nif_args(e: &ActorExecCtx, args_val: i64) -> Result<Vec<DetachedValue>, ()> {
    let rv = RedValue(args_val);
    if rv.is_nil() {
        return Ok(Vec::new());
    }
    if let Some(HeapObject::Array(items)) = e.heap.get(rv) {
        let mut out = Vec::with_capacity(items.len());
        for &item in items {
            out.push(e.heap.detach(item).map_err(|_| ())?);
        }
        return Ok(out);
    }
    Ok(vec![detach_value_for_send(e, args_val)?])
}

fn nif_error_map(msg: String) -> DetachedValue {
    DetachedValue::Map(vec![(
        DetachedValue::Str("error".to_string()),
        DetachedValue::Str(msg),
    )])
}

unsafe extern "C" fn helper_nif_call_sync(
    ctx: *mut VmContext,
    name_val: i64,
    args_val: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(name) = extract_nif_name(e, name_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Ok(args) = detach_nif_args(e, args_val) else {
        return fail_actor(ctx, e, -3);
    };
    let detached = match e.system.nif_call_sync(&name, &args) {
        Ok(d) => d,
        Err(msg) => nif_error_map(msg),
    };
    e.heap
        .attach(detached)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -3))
}

unsafe extern "C" fn helper_nif_call_async(
    ctx: *mut VmContext,
    name_val: i64,
    args_val: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(tag_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(name) = extract_nif_name(e, name_val) else {
        return RED_FALSE;
    };
    let Ok(args) = detach_nif_args(e, args_val) else {
        return fail_actor(ctx, e, -3);
    };
    let reply_tag = if RedValue(tag_raw).is_nil() {
        None
    } else {
        let Ok(d) = detach_value_for_send(e, tag_raw) else {
            return fail_actor(ctx, e, -3);
        };
        Some(d)
    };
    RedValue::from_bool(e.system.nif_call_async(&name, args, e.pid, reply_tag)).0
}

unsafe extern "C" fn helper_register(ctx: *mut VmContext, sym_val: i64, pid_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sym_id = if let Some(id) = RedValue(sym_val).as_symbol() {
        id
    } else if let Ok(s) = e.heap.str_bytes(RedValue(sym_val)) {
        intern_symbol(s)
    } else {
        return RED_FALSE;
    };
    let Some(pid) = decode_actor_id(pid_raw) else {
        return RED_FALSE;
    };
    RedValue::from_bool(e.system.register_name(sym_id, pid)).0
}

unsafe extern "C" fn helper_whereis(ctx: *mut VmContext, sym_val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sym_id = if let Some(id) = RedValue(sym_val).as_symbol() {
        id
    } else if let Ok(s) = e.heap.str_bytes(RedValue(sym_val)) {
        intern_symbol(s)
    } else {
        return RED_NIL;
    };
    match e.system.whereis(sym_id) {
        Some(pid) => RedValue::from_pid(pid.0).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_spawn_supervised(
    ctx: *mut VmContext,
    slot_id: i64,
    init_state: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(max_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(max_r) = RedValue(max_raw).as_int() else {
        return 0;
    };
    if slot_id < 0 || slot_id > u32::MAX as i64 || max_r < 0 {
        return 0;
    }
    e.system
        .spawn_supervised(slot_id as SlotId, init_state, max_r as u32)
        .0 as i64
}

unsafe extern "C" fn helper_tcp_connect(ctx: *mut VmContext, addr_val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(addr) = e.heap.str_bytes(RedValue(addr_val)) else {
        return RedValue::from_int(-1).0;
    };
    match e.system.tcp_connect(addr, e.pid) {
        Ok(sid) => RedValue::from_int(sid.0 as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_float_from_bits(ctx: *mut VmContext, bits: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let f = f64::from_bits(bits as u64);
    e.heap
        .alloc_float(f)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_add(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_add(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_sub(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_sub(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_mul(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_mul(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_div(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    match e.heap.ruby_div(RedValue(a), RedValue(b)) {
        Ok(rv) => rv.0,
        Err(HeapError::DivideByZero) => fail_actor(ctx, e, -11),
        Err(_) => fail_actor(ctx, e, -12),
    }
}

unsafe extern "C" fn helper_ruby_lt(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_lt(RedValue(a), RedValue(b))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_pop_arg(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.arg_stack.pop().unwrap_or(RED_UNDEF)
}

unsafe extern "C" fn helper_obj_class(ctx: *mut VmContext, obj: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    match e.heap.obj_class_id(RedValue(obj)) {
        Some(cid) => RedValue::from_symbol(cid).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_raise(ctx: *mut VmContext, msg: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if e.rescue_depth > 0 {
        e.exception_pending = Some(RedValue(msg));
        RED_UNDEF
    } else {
        let message = e.heap.val_to_string_lossy(RedValue(msg));
        fail_actor_with_info(ctx, e, -20, "UncaughtException", message)
    }
}

unsafe extern "C" fn helper_rescue_enter(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.rescue_depth = e.rescue_depth.saturating_add(1);
    RED_NIL
}

unsafe extern "C" fn helper_rescue_exit(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.rescue_depth = e.rescue_depth.saturating_sub(1);
    RED_NIL
}

unsafe extern "C" fn helper_take_exc(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.exception_pending
        .take()
        .map(|rv| rv.0)
        .unwrap_or(RED_UNDEF)
}

unsafe extern "C" fn helper_has_exc(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_bool(e.exception_pending.is_some()).0
}

unsafe extern "C" fn helper_str_split(ctx: *mut VmContext, s: i64, sep: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_split(RedValue(s), RedValue(sep))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_strip(ctx: *mut VmContext, s: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_strip(RedValue(s))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_arr_join(ctx: *mut VmContext, arr: i64, sep: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .arr_join(RedValue(arr), RedValue(sep))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_str_starts_with(ctx: *mut VmContext, s: i64, p: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_starts_with(RedValue(s), RedValue(p))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_ends_with(ctx: *mut VmContext, s: i64, p: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_ends_with(RedValue(s), RedValue(p))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_replace(ctx: *mut VmContext, s: i64, pat: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(rep) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .str_replace(RedValue(s), RedValue(pat), RedValue(rep))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_to_i(ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_to_i(RedValue(v))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_to_f(ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_to_f(RedValue(v))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_map_keys(ctx: *mut VmContext, m: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_keys(RedValue(m))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_values(ctx: *mut VmContext, m: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_values(RedValue(m))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_delete(ctx: *mut VmContext, m: i64, k: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_delete(RedValue(m), RedValue(k))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_empty(ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_empty(RedValue(v))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_has_key(ctx: *mut VmContext, m: i64, k: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_has_key(RedValue(m), RedValue(k))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_link(ctx: *mut VmContext, target_pid: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(raw) = RedValue(target_pid).as_pid().or_else(|| {
        RedValue(target_pid)
            .as_int()
            .and_then(|v| if v >= 0 { Some(v as u64) } else { None })
    }) else {
        return fail_actor(ctx, e, -12);
    };
    let ok = e.system.link(e.pid, ActorId(raw));
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_trap_exit(ctx: *mut VmContext, flag: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let enabled = RedValue(flag).is_ruby_truthy();
    let ok = e.system.set_trap_exit(e.pid, enabled);
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_port_call(ctx: *mut VmContext, pool_val: i64, op_val: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(payload_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(timeout_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(pool) = extract_nif_name(e, pool_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Some(op) = extract_nif_name(e, op_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Ok(payload) = detach_value_for_send(e, payload_raw) else {
        return fail_actor(ctx, e, -3);
    };
    let timeout_ms =
        RedValue(timeout_raw)
            .as_int()
            .and_then(|v| if v > 0 { Some(v as u64) } else { None });
    let detached = match e.system.port_call_sync(&pool, &op, &payload, timeout_ms) {
        Ok(d) => d,
        Err(msg) => nif_error_map(msg),
    };
    e.heap
        .attach(detached)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -3))
}

unsafe extern "C" fn helper_port_call_async(
    ctx: *mut VmContext,
    pool_val: i64,
    op_val: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(payload_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(tag_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(timeout_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(pool) = extract_nif_name(e, pool_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Some(op) = extract_nif_name(e, op_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Ok(payload) = detach_value_for_send(e, payload_raw) else {
        return fail_actor(ctx, e, -3);
    };
    let reply_tag = if tag_raw == RED_NIL {
        None
    } else {
        let Ok(t) = detach_value_for_send(e, tag_raw) else {
            return fail_actor(ctx, e, -3);
        };
        Some(t)
    };
    let timeout_ms =
        RedValue(timeout_raw)
            .as_int()
            .and_then(|v| if v > 0 { Some(v as u64) } else { None });
    let ok = e
        .system
        .port_call_async(&pool, &op, payload, timeout_ms, e.pid, reply_tag);
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_tls_listen(
    ctx: *mut VmContext,
    port_raw: i64,
    handler_slot_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(key_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(cert_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let (Some(port), Some(slot), Some(cert_path), Some(key_path)) = (
        RedValue(port_raw).as_int(),
        RedValue(handler_slot_raw).as_int(),
        extract_nif_name(e, cert_raw),
        extract_nif_name(e, key_raw),
    ) else {
        return RedValue::from_int(-1).0;
    };
    if !(0..=65535).contains(&port) || slot < 0 || slot > u32::MAX as i64 {
        return RedValue::from_int(-1).0;
    }
    let addr = format!("127.0.0.1:{port}");
    match e
        .system
        .tls_listen_spawn(&addr, &cert_path, &key_path, slot as SlotId)
    {
        Ok((sock_id, _)) => RedValue::from_int(sock_id.0 as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_closure_new(
    ctx: *mut VmContext,
    slot_raw: i64,
    env_arr_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(slot_id) = RedValue(slot_raw).as_int() else {
        return fail_actor(ctx, e, -12);
    };
    if slot_id < 0 || slot_id > u32::MAX as i64 {
        return fail_actor(ctx, e, -12);
    }
    let env = if RedValue(env_arr_raw).is_nil() {
        Vec::new()
    } else if let Some(HeapObject::Array(items)) = e.heap.get(RedValue(env_arr_raw)) {
        items.clone()
    } else {
        return fail_actor(ctx, e, -12);
    };
    e.heap
        .alloc_closure(slot_id as u32, env)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_closure_env_get(
    ctx: *mut VmContext,
    closure_raw: i64,
    idx_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -12);
    };
    if idx < 0 {
        return RED_NIL;
    }
    e.heap
        .closure_env_get(RedValue(closure_raw), idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_closure_call(
    ctx: *mut VmContext,
    closure_raw: i64,
    argc_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(slot_id) = e.heap.closure_slot(RedValue(closure_raw)) else {
        if let Some(argc) = RedValue(argc_raw).as_int() {
            for _ in 0..argc.max(0) {
                let _ = e.arg_stack.pop();
            }
        }
        if e.rescue_depth > 0 {
            if let Ok(msg) = e.heap.alloc_str("TypeError: not a callable Proc") {
                e.exception_pending = Some(msg);
                return RED_UNDEF;
            }
        }
        return fail_actor(ctx, e, -20);
    };
    if (slot_id as usize) >= e.system.max_slots {
        return fail_actor(ctx, e, -20);
    }
    let fn_addr = (*(*ctx).dispatch_base.add(slot_id as usize)).load(Ordering::Acquire);
    if fn_addr == 0 {
        return fail_actor(ctx, e, -20);
    }
    let slot_fn: SlotFn = core::mem::transmute(fn_addr);
    slot_fn(ctx, closure_raw, argc_raw)
}

unsafe extern "C" fn helper_block_push(ctx: *mut VmContext, blk_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if e.block_stack.len() >= MAX_BLOCK_STACK {
        return fail_actor(ctx, e, -7);
    }
    e.block_stack.push(blk_raw);
    RED_NIL
}

unsafe extern "C" fn helper_block_pop(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let _ = e.block_stack.pop();
    RED_NIL
}

unsafe extern "C" fn helper_block_current(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    *e.block_stack.last().unwrap_or(&RED_NIL)
}

enum HttpRawBytes {
    Frozen(Arc<[u8]>),
    Owned(Vec<u8>),
}

unsafe fn helper_http_parse_impl(ctx: *mut VmContext, raw_val: i64, stream_mode: bool) -> i64 {
    let e = exec_ctx(ctx);
    let raw = match e.heap.get(RedValue(raw_val)) {
        Some(HeapObject::FrozenBin(b)) => HttpRawBytes::Frozen(Arc::clone(b)),
        Some(HeapObject::Str(s)) => HttpRawBytes::Owned(s.as_bytes().to_vec()),
        _ => {
            let msg = if stream_mode {
                "http_parse_stream expects string or FrozenBin"
            } else {
                "http_parse_request expects string or FrozenBin"
            };
            return e
                .heap
                .attach(nif_error_map(msg.to_string()))
                .map(|rv| rv.0)
                .unwrap_or_else(|_| fail_actor(ctx, e, -3));
        }
    };
    let slice: &[u8] = match &raw {
        HttpRawBytes::Frozen(b) => b.as_ref(),
        HttpRawBytes::Owned(v) => v.as_slice(),
    };
    match crate::nif::parse_http_bytes_into_heap(&mut e.heap, slice, stream_mode) {
        Ok(rv) => rv.0,
        Err(msg) => e
            .heap
            .attach(nif_error_map(msg))
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -3)),
    }
}

unsafe extern "C" fn helper_http_parse_stream(
    ctx: *mut VmContext,
    raw_val: i64,
    _b: i64,
) -> i64 {
    helper_http_parse_impl(ctx, raw_val, true)
}

unsafe extern "C" fn helper_http_parse_request(
    ctx: *mut VmContext,
    raw_val: i64,
    _b: i64,
) -> i64 {
    helper_http_parse_impl(ctx, raw_val, false)
}

unsafe extern "C" fn helper_map_new_default(
    ctx: *mut VmContext,
    default_val: i64,
    _b: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .alloc_map_with_default(Vec::new(), RedValue(default_val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_map_clear(ctx: *mut VmContext, map: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_clear(RedValue(map))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_regex_quote(ctx: *mut VmContext, s_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(s) = e.heap.str_bytes(RedValue(s_raw)).map(|s| s.to_string()) else {
        return fail_actor(ctx, e, -4);
    };
    let quoted = ActorHeap::regex_quote(&s);
    e.heap
        .alloc_str(quoted)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_ljust(ctx: *mut VmContext, s_raw: i64, width_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let pad_raw = e.arg_stack.pop().unwrap_or(RED_NIL);
    let Some(width) = RedValue(width_raw).as_int() else {
        return fail_actor(ctx, e, -4);
    };
    e.heap
        .str_ljust(RedValue(s_raw), width, RedValue(pad_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_obj_ivar_defined(
    ctx: *mut VmContext,
    obj: i64,
    slot_or_field: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let defined = e
        .heap
        .obj_ivar_defined(RedValue(obj), RedValue(slot_or_field));
    RedValue::from_bool(defined).0
}

unsafe extern "C" fn helper_bit_shl(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    let lv = RedValue(lhs);
    let rv = RedValue(rhs);
    if let (Some(a), Some(b)) = (lv.as_int(), rv.as_int()) {
        let res = if b >= 0 {
            if b >= 63 {
                0
            } else {
                a.wrapping_shl(b as u32)
            }
        } else {
            let s = b.saturating_neg();
            if s >= 63 {
                if a < 0 { -1 } else { 0 }
            } else {
                a >> (s as u32)
            }
        };
        return RedValue::from_int(res).0;
    }
    e.heap
        .push_item(lv, rv)
        .map(|v| v.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_bit_shr(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    let lv = RedValue(lhs);
    let rv = RedValue(rhs);
    let (Some(a), Some(b)) = (lv.as_int(), rv.as_int()) else {
        return fail_actor(ctx, e, -11);
    };
    let res = if b >= 0 {
        if b >= 63 {
            if a < 0 { -1 } else { 0 }
        } else {
            a >> (b as u32)
        }
    } else {
        let s = b.saturating_neg();
        if s >= 63 {
            0
        } else {
            a.wrapping_shl(s as u32)
        }
    };
    RedValue::from_int(res).0
}

unsafe extern "C" fn helper_map_entry_key(ctx: *mut VmContext, map: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -8);
    };
    if idx < 0 {
        return RED_NIL;
    }
    e.heap
        .map_entry_key(RedValue(map), idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_entry_val(ctx: *mut VmContext, map: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -8);
    };
    if idx < 0 {
        return RED_NIL;
    }
    e.heap
        .map_entry_val(RedValue(map), idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

fn builtin_method_exists(class_name: &str, method: &str) -> bool {
    match method {
        "nil?" | "to_s" | "inspect" | "class" | "is_a?" | "kind_of?" | "instance_of?"
        | "respond_to?" => true,
        "freeze" => class_name == "String",
        "length" | "size" | "empty?" => {
            matches!(class_name, "String" | "Array" | "Hash" | "Range")
        }
        "push" => matches!(class_name, "String" | "Array"),
        "include?" => matches!(class_name, "String" | "Array" | "Hash" | "Range"),
        "cover?" | "begin" | "end" | "exclude_end?" | "min" | "max" => class_name == "Range",
        "to_a" | "first" | "last" => matches!(class_name, "Array" | "Range"),
        "split" | "strip" | "start_with?" | "end_with?" | "gsub" | "sub" | "scan" | "ljust" => {
            class_name == "String"
        }
        "match" | "match?" => matches!(class_name, "String" | "Regexp"),
        "source" => class_name == "Regexp",
        "join" => class_name == "Array",
        "to_i" | "to_f" => matches!(class_name, "Integer" | "Float" | "String"),
        "times" | "downto" => class_name == "Integer",
        "keys" | "values" | "delete" | "clear" | "has_key?" | "key?" => class_name == "Hash",
        "call" => class_name == "Proc",
        "each" => matches!(class_name, "Array" | "Hash" | "Range"),
        "map" | "select" | "reject" | "find" | "detect" | "any?" | "all?" | "each_with_index"
        | "reduce" | "inject" => matches!(class_name, "Array" | "Range"),
        _ => false,
    }
}

fn resolve_method_sym(heap: &ActorHeap, mname_raw: i64) -> Option<u32> {
    let rv = RedValue(mname_raw);
    if let Some(sym) = rv.as_symbol() {
        return Some(sym);
    }
    heap.str_bytes(rv).ok().map(intern_symbol)
}

unsafe extern "C" fn helper_dynamic_respond_to(
    ctx: *mut VmContext,
    recv: i64,
    mname_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let cls_sym = e.heap.ruby_class_sym(RedValue(recv));
    let Some(method_sym) = resolve_method_sym(&e.heap, mname_raw) else {
        return RED_FALSE;
    };
    if e.dispatch_snapshot.contains_key(&(cls_sym, method_sym)) {
        return RED_TRUE;
    }
    if let (Some(cls_name), Some(m_name)) = (symbol_name(cls_sym), symbol_name(method_sym)) {
        if builtin_method_exists(&cls_name, &m_name) {
            return RED_TRUE;
        }
    }
    RED_FALSE
}

unsafe extern "C" fn helper_dynamic_send(
    ctx: *mut VmContext,
    recv: i64,
    mname_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let block_v = e.arg_stack.pop().unwrap_or(RED_NIL);
    let kw_map = e.arg_stack.pop().unwrap_or(RED_NIL);
    let pos_arr = e.arg_stack.pop().unwrap_or(RED_NIL);

    let cls_sym = e.heap.ruby_class_sym(RedValue(recv));
    let method_sym = resolve_method_sym(&e.heap, mname_raw);

    let pos_rv = RedValue(pos_arr);
    let is_arr = matches!(e.heap.get(pos_rv), Some(HeapObject::Array(_)));
    let pos_len = if is_arr {
        e.heap.arr_len(pos_rv).unwrap_or(0)
    } else if pos_rv.is_nil() {
        0
    } else {
        1
    };
    let get_pos = |heap: &ActorHeap, idx: usize| -> i64 {
        if is_arr {
            heap.arr_get(pos_rv, idx as i64)
                .map(|r| r.0)
                .unwrap_or(RED_UNDEF)
        } else if idx == 0 && !pos_rv.is_nil() {
            pos_arr
        } else {
            RED_UNDEF
        }
    };

    // Proc#__send__(:call, *args)
    if matches!(e.heap.get(RedValue(recv)), Some(HeapObject::Closure { .. }))
        && method_sym.and_then(symbol_name).as_deref() == Some("call")
    {
        for i in (0..pos_len).rev() {
            let v = get_pos(&e.heap, i);
            if e.arg_stack.len() >= MAX_ARG_STACK {
                return fail_actor(ctx, e, -7);
            }
            e.arg_stack.push(v);
        }
        return helper_closure_call(ctx, recv, RedValue::from_int(pos_len as i64).0);
    }

    let target = method_sym.and_then(|ms| e.dispatch_snapshot.get(&(cls_sym, ms)).cloned());
    let Some(target) = target else {
        let cls_name = symbol_name(cls_sym).unwrap_or_else(|| "Object".to_string());
        let m_str = e.heap.val_to_string_lossy(RedValue(mname_raw));
        let msg = format!("NoMethodError: undefined method '{m_str}' for {cls_name}");
        if e.rescue_depth > 0 {
            if let Ok(s) = e.heap.alloc_str(&msg) {
                e.exception_pending = Some(s);
                return RED_UNDEF;
            }
        }
        return fail_actor_with_info(ctx, e, -20, "NoMethodError", msg);
    };

    if (target.slot as usize) >= e.system.max_slots {
        return fail_actor(ctx, e, -20);
    }
    let fn_addr = (*(*ctx).dispatch_base.add(target.slot as usize)).load(Ordering::Acquire);
    if fn_addr == 0 {
        return fail_actor(ctx, e, -20);
    }

    // Fast path: fixed positional args only, <= 1 param (zero heap allocation!)
    let a1 = if !target.has_rest && target.kw_param_syms.is_empty() && !target.has_kw_rest {
        let np = target.num_params as usize;
        if np == 0 {
            RED_NIL
        } else if np == 1 {
            if pos_len >= 1 {
                get_pos(&e.heap, 0)
            } else {
                RED_UNDEF
            }
        } else {
            for i in (1..np).rev() {
                let v = if i < pos_len {
                    get_pos(&e.heap, i)
                } else {
                    RED_UNDEF
                };
                if e.arg_stack.len() >= MAX_ARG_STACK {
                    return fail_actor(ctx, e, -7);
                }
                e.arg_stack.push(v);
            }
            if pos_len >= 1 {
                get_pos(&e.heap, 0)
            } else {
                RED_UNDEF
            }
        }
    } else {
        let np = target.num_params as usize;
        let mut all_params = Vec::with_capacity(
            np + usize::from(target.has_rest)
                + target.kw_param_syms.len()
                + usize::from(target.has_kw_rest),
        );
        for i in 0..np {
            all_params.push(if i < pos_len {
                get_pos(&e.heap, i)
            } else {
                RED_UNDEF
            });
        }
        if target.has_rest {
            let rest_rv = if is_arr {
                match e.heap.array_items_cloned(pos_rv) {
                    Ok(items) => {
                        let tail = if np < items.len() {
                            items[np..].to_vec()
                        } else {
                            Vec::new()
                        };
                        match e.heap.alloc_array(tail) {
                            Ok(r) => r,
                            Err(err) => return fail_heap_err(ctx, e, err, -6),
                        }
                    }
                    Err(err) => return fail_heap_err(ctx, e, err, -6),
                }
            } else {
                let mut v = Vec::new();
                if np == 0 && !pos_rv.is_nil() {
                    v.push(pos_rv);
                }
                match e.heap.alloc_array(v) {
                    Ok(r) => r,
                    Err(err) => return fail_heap_err(ctx, e, err, -6),
                }
            };
            all_params.push(rest_rv.0);
        }
        if !target.kw_param_syms.is_empty() || target.has_kw_rest {
            let km = if matches!(e.heap.get(RedValue(kw_map)), Some(HeapObject::Map(_))) {
                RedValue(kw_map)
            } else {
                match e.heap.alloc_map(Vec::new()) {
                    Ok(r) => r,
                    Err(err) => return fail_heap_err(ctx, e, err, -8),
                }
            };
            for &ksym in &target.kw_param_syms {
                let kr = RedValue::from_symbol(ksym);
                let val = if e.heap.map_has_key(km, kr).unwrap_or(false) {
                    e.heap.map_get(km, kr).map(|r| r.0).unwrap_or(RED_UNDEF)
                } else {
                    RED_UNDEF
                };
                all_params.push(val);
            }
            if target.has_kw_rest {
                if target.kw_param_syms.is_empty() {
                    all_params.push(km.0);
                } else {
                    let rest_m = match e.heap.alloc_map(Vec::new()) {
                        Ok(r) => r,
                        Err(err) => return fail_heap_err(ctx, e, err, -8),
                    };
                    let _ = e.heap.map_merge_into(rest_m, km);
                    for &ksym in &target.kw_param_syms {
                        let _ = e.heap.map_delete(rest_m, RedValue::from_symbol(ksym));
                    }
                    all_params.push(rest_m.0);
                }
            }
        }
        for &extra in all_params.iter().skip(1).rev() {
            if e.arg_stack.len() >= MAX_ARG_STACK {
                return fail_actor(ctx, e, -7);
            }
            e.arg_stack.push(extra);
        }
        all_params.first().copied().unwrap_or(RED_NIL)
    };

    if e.block_stack.len() >= MAX_BLOCK_STACK {
        return fail_actor(ctx, e, -7);
    }
    e.block_stack.push(block_v);
    let prev_slot = e.current_slot;
    let prev_line = e.current_line;
    e.call_stack.push((target.slot, 0));
    e.current_slot = target.slot;
    e.current_line = 0;

    let slot_fn: SlotFn = core::mem::transmute(fn_addr);
    let res = slot_fn(ctx, recv, a1);

    e.call_stack.pop();
    e.current_slot = prev_slot;
    e.current_line = prev_line;
    e.block_stack.pop();
    res
}

unsafe extern "C" fn helper_frame_push(ctx: *mut VmContext, slot_raw: i64, line_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let slot_id = slot_raw.max(0) as u32;
    let line = line_raw.max(0) as u32;
    if e.call_stack.len() < 1024 {
        e.call_stack.push((slot_id, line));
    }
    e.current_slot = slot_id;
    e.current_line = line;
    RED_NIL
}

unsafe extern "C" fn helper_frame_pop(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.call_stack.pop();
    if let Some(&(s, l)) = e.call_stack.last() {
        e.current_slot = s;
        e.current_line = l;
    }
    RED_NIL
}

unsafe extern "C" fn helper_set_line(ctx: *mut VmContext, line_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let line = line_raw.max(0) as u32;
    e.current_line = line;
    if let Some(top) = e.call_stack.last_mut() {
        top.1 = line;
    }
    RED_NIL
}

unsafe extern "C" fn helper_recv_try(ctx: *mut VmContext, filter_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(filter) = ReceiveFilter::from_heap_val(&e.heap, filter_raw) else {
        return fail_actor(ctx, e, -3);
    };
    let actor_arc = e.system.actors.get(e.pid);
    let Some(arc) = actor_arc else {
        return RED_UNDEF;
    };
    let matched = {
        let mut actor = arc.lock().unwrap();
        let pos = actor
            .mailbox
            .iter()
            .position(|m| filter.matches(&m.payload));
        pos.and_then(|idx| actor.mailbox.remove(idx))
    };
    let Some(msg) = matched else {
        return RED_UNDEF;
    };
    e.system
        .metrics
        .messages_processed
        .fetch_add(1, Ordering::Relaxed);
    (*ctx).self_val = msg.from.0 as i64;
    match e.heap.attach(msg.payload) {
        Ok(rv) => rv.0,
        Err(_) => fail_actor(ctx, e, -2),
    }
}

unsafe extern "C" fn helper_coro_suspend(
    ctx: *mut VmContext,
    frame_raw: i64,
    filter_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let timeout_raw = e.arg_stack.pop().unwrap_or(RED_NIL);
    let timeout_rv = RedValue(timeout_raw);
    let timeout_ms = if timeout_rv.is_nil() {
        None
    } else if let Some(ms) = timeout_rv.as_int() {
        if ms <= 0 {
            return RED_FALSE;
        }
        Some(ms as u64)
    } else {
        let _ = fail_actor(ctx, e, -3);
        return RED_FALSE;
    };
    let Ok(filter) = ReceiveFilter::from_heap_val(&e.heap, filter_raw) else {
        let _ = fail_actor(ctx, e, -3);
        return RED_FALSE;
    };
    e.suspended = Some(SuspendRequest {
        frame: RedValue(frame_raw),
        filter,
        timeout_ms,
    });
    RED_TRUE
}

unsafe extern "C" fn helper_coro_take_frame(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.resume_frame.take().map_or(RED_NIL, |r| r.0)
}

unsafe extern "C" fn helper_monitor(ctx: *mut VmContext, target_pid: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(target) = decode_actor_id(target_pid) else {
        return fail_actor(ctx, e, -12);
    };
    let ok = e.system.monitor_structured(e.pid, target);
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_node_connect(ctx: *mut VmContext, addr_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(addr) = e.heap.str_bytes(RedValue(addr_raw)) else {
        return fail_actor(ctx, e, -13);
    };
    match e.system.dist.connect_node_from_inner(addr) {
        Ok(name) => e
            .heap
            .alloc_str(name)
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -2)),
        Err(_) => RED_NIL,
    }
}

unsafe extern "C" fn helper_whereis_remote(
    ctx: *mut VmContext,
    node_raw: i64,
    reg_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(node_name) = extract_nif_name(e, node_raw) else {
        return RED_NIL;
    };
    let Some(reg_name) = extract_nif_name(e, reg_raw) else {
        return RED_NIL;
    };
    let sym_id = intern_symbol(&reg_name);
    match e
        .system
        .dist
        .whereis_remote(&node_name, sym_id, Duration::from_secs(2))
    {
        Some(pid) => RedValue::from_pid(pid.0).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_node_self(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    match e.system.dist.node_name() {
        Some(name) => e
            .heap
            .alloc_str(name)
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -2)),
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_nodes(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let names = e.system.dist.connected_nodes();
    let mut vals = Vec::with_capacity(names.len());
    for n in names {
        match e.heap.alloc_str(n) {
            Ok(rv) => vals.push(rv),
            Err(_) => return fail_actor(ctx, e, -2),
        }
    }
    e.heap
        .alloc_array(vals)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -2))
}

unsafe extern "C" fn actor_yield_trampoline(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sys = e.system;
    sys.metrics.preemptions.fetch_add(1, Ordering::Relaxed);

    let budget = sys.reductions_per_slice as i64;
    let remaining = (*ctx).reductions;
    let spent = budget.saturating_sub(remaining).max(1) as u64;
    e.used_reductions = e.used_reductions.saturating_add(spent);

    if e.killed.load(Ordering::Acquire) {
        e.crashed = Some(ExitReason::Killed);
        return 1;
    }
    if let Some(limit) = e.max_total_reductions {
        if e.used_reductions >= limit {
            e.crashed = Some(ExitReason::ReductionLimit);
            return 1;
        }
    }
    if e.crashed.is_some() {
        return 1;
    }

    (*ctx).reductions = budget;

    if e.yield_depth < MAX_PREEMPT_YIELD_DEPTH {
        let next_pid = WORKER_IDX
            .with(|c| c.get())
            .and_then(|my_idx| sys.run_queues.try_pop(my_idx));
        if let Some(pid) = next_pid {
            sys.execute_one_turn(pid, e.yield_depth + 1);
        }
        thread::yield_now();
    }

    0
}

pub(crate) struct ActorSystemInner {
    engine: Mutex<CodeKvEngine>,
    dispatch_base: usize,
    rt_helpers: usize,
    max_slots: usize,
    reductions_per_slice: u64,
    next_pid: AtomicU64,
    actors: ActorTable,
    run_queues: RunQueues,
    pending_turns: AtomicUsize,
    idle_lock: Mutex<()>,
    idle_cv: Condvar,
    shutdown: AtomicBool,
    metrics: AtomicActorMetrics,
    reactor: Arc<IoReactor>,
    nifs: NifRegistry,
    ports: PortRegistry,
    dirty_queue: Mutex<VecDeque<DirtyJob>>,
    dirty_cv: Condvar,
    registry: Mutex<HashMap<u32, ActorId>>,
    next_sup_group: AtomicU64,
    sup_groups: Mutex<HashMap<SupervisorGroupId, SupervisorGroup>>,
    capture_output: AtomicBool,
    captured_output: Mutex<Vec<String>>,
    dist: Arc<DistRuntime>,
    max_heap_objects: AtomicUsize,
    dispatch_table: Mutex<Arc<HashMap<(u32, u32), DispatchTarget>>>,
    slot_debug: Mutex<Arc<HashMap<SlotId, SlotDebugInfo>>>,
}

/// BEAM-style share-nothing preemptive actor runtime backed by `CodeKvEngine`.
pub struct ActorSystem {
    inner: Arc<ActorSystemInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    dirty_workers: Mutex<Vec<JoinHandle<()>>>,
    reactor_threads: Mutex<Vec<JoinHandle<()>>>,
}

impl ActorSystem {
    pub fn open(
        path: impl AsRef<Path>,
        max_slots: usize,
        arena_capacity: usize,
        num_workers: usize,
        reductions_per_slice: u64,
    ) -> io::Result<Arc<Self>> {
        let mut engine = CodeKvEngine::open(path, max_slots, arena_capacity)?;
        let worker_count = num_workers.clamp(1, 16);
        let reactor_shards = worker_count.clamp(1, 4);
        let reactor = Arc::new(IoReactor::new_sharded(reactor_shards)?);
        let helpers: [SlotFn; 136] = [
            helper_self_pid,
            helper_send,
            helper_spawn,
            helper_heap_alloc,
            helper_heap_load,
            helper_heap_store,
            helper_crash,
            helper_mri_to_zend,
            helper_zend_to_mri,
            helper_send,
            helper_str_from_sym,
            helper_str_concat,
            helper_str_push,
            helper_str_len,
            helper_str_freeze,
            helper_arr_new,
            helper_arr_push,
            helper_arr_get,
            helper_push_arg,
            helper_arr_set,
            helper_arr_len,
            helper_map_new,
            helper_map_get,
            helper_map_set,
            helper_map_len,
            helper_obj_new,
            helper_obj_get_field,
            helper_obj_set_field,
            helper_val_eq,
            helper_type_of,
            helper_php_truthy,
            helper_php_add,
            helper_send_after,
            helper_tcp_write,
            helper_tcp_close,
            helper_tcp_listen,
            helper_tcp_local_port,
            helper_puts,
            helper_to_str,
            helper_str_contains,
            helper_len,
            helper_push,
            helper_index_get,
            helper_index_set,
            helper_int_div,
            helper_int_mod,
            helper_nif_call_sync,
            helper_nif_call_async,
            helper_register,
            helper_whereis,
            helper_spawn_supervised,
            helper_tcp_connect,
            helper_float_from_bits,
            helper_ruby_add,
            helper_ruby_sub,
            helper_ruby_mul,
            helper_ruby_div,
            helper_ruby_lt,
            helper_pop_arg,
            helper_obj_class,
            helper_raise,
            helper_rescue_enter,
            helper_rescue_exit,
            helper_take_exc,
            helper_has_exc,
            helper_str_split,
            helper_str_strip,
            helper_arr_join,
            helper_str_starts_with,
            helper_str_ends_with,
            helper_str_replace,
            helper_to_i,
            helper_to_f,
            helper_map_keys,
            helper_map_values,
            helper_map_delete,
            helper_empty,
            helper_has_key,
            helper_link,
            helper_trap_exit,
            helper_port_call,
            helper_port_call_async,
            helper_tls_listen,
            helper_closure_new,
            helper_closure_env_get,
            helper_closure_call,
            helper_block_push,
            helper_block_pop,
            helper_block_current,
            helper_recv_try,
            helper_coro_suspend,
            helper_coro_take_frame,
            helper_monitor,
            helper_node_connect,
            helper_whereis_remote,
            helper_node_self,
            helper_nodes,
            helper_obj_new_sized,
            helper_obj_get_slot,
            helper_obj_set_slot,
            helper_ruby_class,
            helper_is_a,
            helper_range_new,
            helper_range_new_excl,
            helper_range_to_a,
            helper_include,
            helper_range_bounds,
            helper_regex_new,
            helper_regex_match_index,
            helper_regex_match,
            helper_regex_match_bool,
            helper_regex_scan,
            helper_regex_sub,
            helper_regex_gsub,
            helper_regex_source,
            helper_arg_count,
            helper_push_args_array,
            helper_map_merge,
            helper_arr_extend,
            helper_arr_slice,
            helper_http_parse_stream,
            helper_http_parse_request,
            helper_map_new_default,
            helper_map_clear,
            helper_regex_quote,
            helper_str_ljust,
            helper_obj_ivar_defined,
            helper_bit_shl,
            helper_bit_shr,
            helper_map_entry_key,
            helper_map_entry_val,
            helper_dynamic_send,
            helper_dynamic_respond_to,
            helper_frame_push,
            helper_frame_pop,
            helper_set_line,
        ];
        for (idx, h) in helpers.into_iter().enumerate() {
            engine.register_helper(idx, h);
        }
        let dispatch_base = engine.dispatch_base_ptr() as usize;
        let rt_helpers = engine.rt_helpers_ptr() as usize;
        let slice = reductions_per_slice.max(1).min(i64::MAX as u64 / 4);

        let inner = Arc::new(ActorSystemInner {
            engine: Mutex::new(engine),
            dispatch_base,
            rt_helpers,
            max_slots,
            reductions_per_slice: slice,
            next_pid: AtomicU64::new(1),
            actors: ActorTable::new(),
            run_queues: RunQueues::new(worker_count),
            pending_turns: AtomicUsize::new(0),
            idle_lock: Mutex::new(()),
            idle_cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
            metrics: AtomicActorMetrics::new(),
            reactor,
            nifs: NifRegistry::new_with_builtins(),
            ports: PortRegistry::new(),
            dirty_queue: Mutex::new(VecDeque::new()),
            dirty_cv: Condvar::new(),
            registry: Mutex::new(HashMap::new()),
            next_sup_group: AtomicU64::new(1),
            sup_groups: Mutex::new(HashMap::new()),
            capture_output: AtomicBool::new(false),
            captured_output: Mutex::new(Vec::new()),
            dist: DistRuntime::new(),
            max_heap_objects: AtomicUsize::new(DEFAULT_MAX_ACTOR_OBJECTS),
            dispatch_table: Mutex::new(Arc::new(HashMap::new())),
            slot_debug: Mutex::new(Arc::new(HashMap::new())),
        });
        inner.dist.bind_system(&inner);

        let mut handles = Vec::with_capacity(worker_count);
        for worker_idx in 0..worker_count {
            let inner_cloned = Arc::clone(&inner);
            handles.push(thread::spawn(move || inner_cloned.worker_loop(worker_idx)));
        }

        let mut dirty_handles = Vec::with_capacity(DIRTY_IO_WORKERS);
        for _ in 0..DIRTY_IO_WORKERS {
            let inner_dirty = Arc::clone(&inner);
            dirty_handles.push(thread::spawn(move || inner_dirty.dirty_worker_loop()));
        }

        let mut reactor_handles = Vec::with_capacity(reactor_shards);
        for shard_idx in 0..reactor_shards {
            let inner_reactor = Arc::clone(&inner);
            reactor_handles.push(thread::spawn(move || {
                let reactor_ref = Arc::clone(&inner_reactor.reactor);
                reactor_ref.run_shard_loop(shard_idx, &inner_reactor);
            }));
        }

        Ok(Arc::new(Self {
            inner,
            workers: Mutex::new(handles),
            dirty_workers: Mutex::new(dirty_handles),
            reactor_threads: Mutex::new(reactor_handles),
        }))
    }

    pub fn down_message(pid: ActorId) -> i64 {
        ActorSystemInner::down_message(pid)
    }

    pub fn quality(&self, slot_id: SlotId) -> CoatQuality {
        self.inner.quality(slot_id)
    }

    pub fn matches_active_key(&self, slot_id: SlotId, expected: SlotKey) -> bool {
        self.inner.matches_active_key(slot_id, expected)
    }

    pub fn manifest(&self) -> Option<SlabManifest> {
        self.inner.manifest()
    }

    pub fn set_manifest(&self, manifest: &SlabManifest) -> io::Result<()> {
        self.inner.set_manifest(manifest)
    }

    pub fn invalidate_slot(&self, slot_id: SlotId) -> io::Result<Vec<SlotId>> {
        self.inner.invalidate_slot(slot_id)
    }

    pub fn transitive_rev_deps(&self, slot_id: SlotId) -> Vec<SlotId> {
        self.inner.transitive_rev_deps(slot_id)
    }

    pub fn paint_actor_ir(
        &self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        ir: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        self.inner.paint_actor_ir(slot_id, key, quality, ir)
    }

    pub fn repaint_actor_ir(
        &self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        ir: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        self.inner.repaint_actor_ir(slot_id, key, quality, ir)
    }

    pub fn paint_yarv_actor(
        &self,
        slot_id: SlotId,
        ns: &str,
        yarv_text: &str,
        epoch: u64,
        quality: CoatQuality,
    ) -> Result<PaintOutcome, String> {
        self.inner
            .paint_yarv_actor(slot_id, ns, yarv_text, epoch, quality)
    }

    pub fn paint_zend_actor(
        &self,
        slot_id: SlotId,
        ns: &str,
        zend_text: &str,
        epoch: u64,
        quality: CoatQuality,
    ) -> Result<PaintOutcome, String> {
        self.inner
            .paint_zend_actor(slot_id, ns, zend_text, epoch, quality)
    }

    pub fn spawn(&self, slot_id: SlotId, init_state: i64) -> ActorId {
        self.inner.spawn(slot_id, init_state)
    }

    pub fn spawn_with_budget(
        &self,
        slot_id: SlotId,
        init_state: i64,
        max_total_reductions: Option<u64>,
    ) -> ActorId {
        self.inner
            .spawn_with_budget(slot_id, init_state, max_total_reductions)
    }

    pub fn spawn_supervised(&self, slot_id: SlotId, init_state: i64, max_restarts: u32) -> ActorId {
        self.inner
            .spawn_supervised(slot_id, init_state, max_restarts)
    }

    pub fn monitor(&self, watcher: ActorId, target: ActorId) -> bool {
        self.inner.monitor_internal(watcher, target, false)
    }

    pub fn monitor_structured(&self, watcher: ActorId, target: ActorId) -> bool {
        self.inner.monitor_internal(watcher, target, true)
    }

    pub fn start_node(&self, cfg: NodeConfig) -> io::Result<SocketAddr> {
        self.inner.dist.start_node(cfg, Arc::clone(&self.inner))
    }

    pub fn connect_node(&self, addr: &str) -> io::Result<String> {
        self.inner.dist.connect_node(addr, Arc::clone(&self.inner))
    }

    pub fn disconnect_node(&self, peer_name: &str) -> bool {
        self.inner.dist.disconnect_node(peer_name)
    }

    pub fn connected_nodes(&self) -> Vec<String> {
        self.inner.dist.connected_nodes()
    }

    pub fn node_name(&self) -> Option<String> {
        self.inner.dist.node_name()
    }

    pub fn whereis_remote(
        &self,
        node_name: &str,
        sym_id: u32,
        timeout: Duration,
    ) -> Option<ActorId> {
        self.inner.dist.whereis_remote(node_name, sym_id, timeout)
    }

    pub fn link(&self, a: ActorId, b: ActorId) -> bool {
        self.inner.link(a, b)
    }

    pub fn set_trap_exit(&self, pid: ActorId, enabled: bool) -> bool {
        self.inner.set_trap_exit(pid, enabled)
    }

    pub fn set_max_mailbox(&self, pid: ActorId, cap: usize) -> bool {
        self.inner.set_max_mailbox(pid, cap)
    }

    pub fn send(&self, from: ActorId, to: ActorId, value: i64) -> bool {
        self.inner.send(from, to, value)
    }

    pub fn send_detached(&self, from: ActorId, to: ActorId, payload: DetachedValue) -> bool {
        self.inner.send_detached(from, to, payload)
    }

    pub fn kill(&self, pid: ActorId) -> bool {
        self.inner.kill(pid)
    }

    pub fn actor_state(&self, pid: ActorId) -> Option<i64> {
        self.inner.actor_state(pid)
    }

    pub fn actor_detached_state(&self, pid: ActorId) -> Option<DetachedValue> {
        self.inner.actor_detached_state(pid)
    }

    pub fn actor_heap_object_count(&self, pid: ActorId) -> Option<usize> {
        self.inner.actor_heap_object_count(pid)
    }

    pub fn actor_status(&self, pid: ActorId) -> Option<ActorStatus> {
        self.inner.actor_status(pid)
    }

    pub fn set_max_heap_objects(&self, max_objects: usize) {
        self.inner
            .max_heap_objects
            .store(max_objects.max(1), Ordering::Relaxed);
    }

    pub fn max_heap_objects(&self) -> usize {
        self.inner.max_heap_objects.load(Ordering::Relaxed)
    }

    pub fn actor_last_crash(&self, pid: ActorId) -> Option<ActorCrashInfo> {
        self.inner.actor_last_crash(pid)
    }

    pub fn set_method_dispatch_table(&self, table: HashMap<(u32, u32), DispatchTarget>) {
        *self.inner.dispatch_table.lock().unwrap() = Arc::new(table);
    }

    pub fn set_slot_debug_info(&self, info: HashMap<SlotId, SlotDebugInfo>) {
        *self.inner.slot_debug.lock().unwrap() = Arc::new(info);
    }

    pub fn slot_debug_snapshot(&self) -> Arc<HashMap<SlotId, SlotDebugInfo>> {
        Arc::clone(&self.inner.slot_debug.lock().unwrap())
    }

    pub fn dispatch_table_snapshot(&self) -> Arc<HashMap<(u32, u32), DispatchTarget>> {
        Arc::clone(&self.inner.dispatch_table.lock().unwrap())
    }

    pub fn actor_reductions(&self, pid: ActorId) -> Option<u64> {
        self.inner.actor_reductions(pid)
    }

    pub fn metrics(&self) -> ActorMetrics {
        self.inner.metrics()
    }

    pub fn actor_count(&self) -> usize {
        self.inner.actors.len()
    }

    pub fn wait_idle(&self, timeout: Duration) -> bool {
        self.inner.wait_idle(timeout)
    }

    pub fn send_after(&self, from: ActorId, to: ActorId, delay: Duration, value: i64) {
        self.inner
            .send_after_detached(from, to, delay, DetachedValue::Imm(value));
    }

    pub fn send_after_detached(
        &self,
        from: ActorId,
        to: ActorId,
        delay: Duration,
        payload: DetachedValue,
    ) {
        self.inner.send_after_detached(from, to, delay, payload);
    }

    pub fn tcp_listen_spawn(
        &self,
        addr: &str,
        handler_slot: SlotId,
    ) -> io::Result<(SocketId, SocketAddr)> {
        self.inner.tcp_listen_spawn(addr, handler_slot)
    }

    pub fn tls_listen_spawn(
        &self,
        addr: &str,
        cert_path: &str,
        key_path: &str,
        handler_slot: SlotId,
    ) -> io::Result<(SocketId, SocketAddr)> {
        self.inner
            .tls_listen_spawn(addr, cert_path, key_path, handler_slot)
    }

    /// Stops accepting new connections on all listeners and waits up to
    /// `drain_timeout` for active connections and pending actor turns to drain.
    pub fn graceful_shutdown(&self, drain_timeout: Duration) -> bool {
        self.inner.reactor.close_all_listeners();
        let deadline = std::time::Instant::now() + drain_timeout;
        loop {
            let io_m = self.inner.reactor.metrics();
            let pending = self.inner.pending_turns.load(Ordering::Acquire);
            if io_m.active_conns == 0 && pending == 0 {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn tcp_listen_notify(
        &self,
        addr: &str,
        owner_pid: ActorId,
    ) -> io::Result<(SocketId, SocketAddr)> {
        self.inner.tcp_listen_notify(addr, owner_pid)
    }

    pub fn tcp_write(&self, sock_id: SocketId, bytes: &[u8]) -> io::Result<usize> {
        self.inner.tcp_write(sock_id, bytes)
    }

    pub fn tcp_close(&self, sock_id: SocketId) -> bool {
        self.inner.tcp_close(sock_id)
    }

    pub fn tcp_local_addr(&self, sock_id: SocketId) -> Option<SocketAddr> {
        self.inner.tcp_local_addr(sock_id)
    }

    pub fn io_metrics(&self) -> IoMetrics {
        self.inner.io_metrics()
    }

    pub fn io_reactor_shards(&self) -> usize {
        self.inner.reactor.shard_count()
    }

    pub fn enable_output_capture(&self, enabled: bool) {
        self.inner.capture_output.store(enabled, Ordering::Release);
    }

    pub fn take_captured_output(&self) -> Vec<String> {
        std::mem::take(&mut *self.inner.captured_output.lock().unwrap())
    }

    pub fn register_nif(&self, name: &str, kind: NifKind, func: NifFn) {
        self.inner.nifs.register(name, kind, func);
    }

    pub fn register_port_pool(&self, cfg: PortPoolConfig) -> io::Result<()> {
        self.inner.ports.register(cfg)
    }

    pub fn port_metrics(&self, pool: &str) -> Option<PortMetrics> {
        self.inner.ports.get(pool).map(|p| p.metrics())
    }

    pub fn port_call_sync(
        &self,
        pool: &str,
        op: &str,
        payload: &DetachedValue,
        timeout_ms: Option<u64>,
    ) -> Result<DetachedValue, String> {
        self.inner.port_call_sync(pool, op, payload, timeout_ms)
    }

    pub fn port_call_async(
        &self,
        pool: &str,
        op: &str,
        payload: DetachedValue,
        timeout_ms: Option<u64>,
        reply_to: ActorId,
        reply_tag: Option<DetachedValue>,
    ) -> bool {
        self.inner
            .port_call_async(pool, op, payload, timeout_ms, reply_to, reply_tag)
    }

    pub fn nif_call_sync(
        &self,
        name: &str,
        args: &[DetachedValue],
    ) -> Result<DetachedValue, String> {
        self.inner.nif_call_sync(name, args)
    }

    pub fn nif_call_async(
        &self,
        name: &str,
        args: Vec<DetachedValue>,
        reply_to: ActorId,
        reply_tag: Option<DetachedValue>,
    ) -> bool {
        self.inner.nif_call_async(name, args, reply_to, reply_tag)
    }

    pub fn register_name(&self, sym_id: u32, pid: ActorId) -> bool {
        self.inner.register_name(sym_id, pid)
    }

    pub fn whereis(&self, sym_id: u32) -> Option<ActorId> {
        self.inner.whereis(sym_id)
    }

    pub fn unregister_name(&self, sym_id: u32) -> bool {
        self.inner.unregister_name(sym_id)
    }

    pub fn spawn_supervisor_group(
        &self,
        strategy: RestartStrategy,
        specs: &[(SlotId, i64)],
        max_restarts: u32,
    ) -> (SupervisorGroupId, Vec<ActorId>) {
        self.inner
            .spawn_supervisor_group(strategy, specs, max_restarts)
    }

    pub fn tcp_connect(&self, addr: &str, owner_pid: ActorId) -> io::Result<SocketId> {
        self.inner.tcp_connect(addr, owner_pid)
    }
}

impl Drop for ActorSystem {
    fn drop(&mut self) {
        self.inner.dist.shutdown();
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.inner.reactor.wake();
        let reactor_handles = std::mem::take(&mut *self.reactor_threads.lock().unwrap());
        for h in reactor_handles {
            let _ = h.join();
        }
        {
            let _dq = self.inner.dirty_queue.lock().unwrap();
            self.inner.dirty_cv.notify_all();
        }
        let dirty_handles = std::mem::take(&mut *self.dirty_workers.lock().unwrap());
        for h in dirty_handles {
            let _ = h.join();
        }
        self.inner.run_queues.notify_all();
        let handles = std::mem::take(&mut *self.workers.lock().unwrap());
        for h in handles {
            let _ = h.join();
        }
        self.inner.ports.shutdown_all();
    }
}

impl ActorSystemInner {
    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub(crate) fn record_output(&self, line: String) {
        if self.capture_output.load(Ordering::Acquire) {
            self.captured_output.lock().unwrap().push(line);
        } else {
            println!("{line}");
        }
    }

    pub(crate) fn send_after_detached(
        &self,
        from: ActorId,
        to: ActorId,
        delay: Duration,
        payload: DetachedValue,
    ) {
        self.reactor.schedule_timer(from, to, delay, payload);
    }

    pub(crate) fn tcp_listen_spawn(
        &self,
        addr: &str,
        handler_slot: SlotId,
    ) -> io::Result<(SocketId, SocketAddr)> {
        self.reactor
            .tcp_listen(addr, AcceptMode::SpawnPerConn { handler_slot })
    }

    pub(crate) fn tls_listen_spawn(
        &self,
        addr: &str,
        cert_path: &str,
        key_path: &str,
        handler_slot: SlotId,
    ) -> io::Result<(SocketId, SocketAddr)> {
        self.reactor.tls_listen(
            addr,
            cert_path,
            key_path,
            AcceptMode::SpawnPerConn { handler_slot },
        )
    }

    pub(crate) fn tcp_listen_notify(
        &self,
        addr: &str,
        owner_pid: ActorId,
    ) -> io::Result<(SocketId, SocketAddr)> {
        self.reactor
            .tcp_listen(addr, AcceptMode::NotifyOwner { owner_pid })
    }

    pub(crate) fn tcp_write(&self, sock_id: SocketId, bytes: &[u8]) -> io::Result<usize> {
        self.reactor.tcp_write(sock_id, bytes)
    }

    pub(crate) fn tcp_close(&self, sock_id: SocketId) -> bool {
        self.reactor.tcp_close(sock_id)
    }

    pub(crate) fn tcp_local_addr(&self, sock_id: SocketId) -> Option<SocketAddr> {
        self.reactor.tcp_local_addr(sock_id)
    }

    pub(crate) fn io_metrics(&self) -> IoMetrics {
        self.reactor.metrics()
    }

    pub(crate) fn tcp_connect(&self, addr: &str, owner_pid: ActorId) -> io::Result<SocketId> {
        self.reactor.tcp_connect(addr, owner_pid)
    }

    pub(crate) fn nif_call_sync(
        &self,
        name: &str,
        args: &[DetachedValue],
    ) -> Result<DetachedValue, String> {
        self.metrics.nif_sync_calls.fetch_add(1, Ordering::Relaxed);
        self.nifs.call_sync(name, args)
    }

    pub(crate) fn nif_call_async(
        &self,
        name: &str,
        args: Vec<DetachedValue>,
        reply_to: ActorId,
        reply_tag: Option<DetachedValue>,
    ) -> bool {
        let Some((kind, _)) = self.nifs.lookup(name) else {
            return false;
        };
        if kind == NifKind::Fast {
            let out = match self.nifs.call_sync(name, &args) {
                Ok(d) => d,
                Err(msg) => nif_error_map(msg),
            };
            self.metrics.nif_async_calls.fetch_add(1, Ordering::Relaxed);
            let payload = match reply_tag {
                Some(tag) => DetachedValue::Array(vec![tag, out]),
                None => out,
            };
            return self.send_detached(ActorId(0), reply_to, payload);
        }
        self.metrics.nif_async_calls.fetch_add(1, Ordering::Relaxed);
        self.pending_turns.fetch_add(1, Ordering::AcqRel);
        {
            let mut dq = self.dirty_queue.lock().unwrap();
            dq.push_back(DirtyJob {
                kind: DirtyJobKind::Nif {
                    nif_name: name.to_string(),
                    args,
                },
                reply_to,
                reply_tag,
            });
            self.dirty_cv.notify_one();
        }
        true
    }

    pub(crate) fn port_call_sync(
        &self,
        pool_name: &str,
        op: &str,
        payload: &DetachedValue,
        timeout_ms: Option<u64>,
    ) -> Result<DetachedValue, String> {
        let pool = self
            .ports
            .get(pool_name)
            .ok_or_else(|| format!("unknown port pool '{pool_name}'"))?;
        pool.call(op, payload, timeout_ms)
    }

    pub(crate) fn port_call_async(
        &self,
        pool_name: &str,
        op: &str,
        payload: DetachedValue,
        timeout_ms: Option<u64>,
        reply_to: ActorId,
        reply_tag: Option<DetachedValue>,
    ) -> bool {
        if self.ports.get(pool_name).is_none() {
            return false;
        }
        self.pending_turns.fetch_add(1, Ordering::AcqRel);
        {
            let mut dq = self.dirty_queue.lock().unwrap();
            dq.push_back(DirtyJob {
                kind: DirtyJobKind::Port {
                    pool: pool_name.to_string(),
                    op: op.to_string(),
                    payload,
                    timeout_ms: timeout_ms.unwrap_or(0),
                },
                reply_to,
                reply_tag,
            });
            self.dirty_cv.notify_one();
        }
        true
    }

    pub(crate) fn register_name(&self, sym_id: u32, pid: ActorId) -> bool {
        let alive = {
            let Some(arc) = self.actors.get(pid) else {
                return false;
            };
            let st = arc.lock().unwrap().status;
            !matches!(st, ActorStatus::Dead(_))
        };
        if !alive {
            return false;
        }
        self.registry.lock().unwrap().insert(sym_id, pid);
        true
    }

    pub(crate) fn whereis(&self, sym_id: u32) -> Option<ActorId> {
        let pid = *self.registry.lock().unwrap().get(&sym_id)?;
        let alive = self
            .actor_status(pid)
            .is_some_and(|st| !matches!(st, ActorStatus::Dead(_)));
        if alive {
            Some(pid)
        } else {
            None
        }
    }

    pub(crate) fn unregister_name(&self, sym_id: u32) -> bool {
        self.registry.lock().unwrap().remove(&sym_id).is_some()
    }

    fn unregister_pid(&self, pid: ActorId) {
        self.registry.lock().unwrap().retain(|_, &mut v| v != pid);
    }

    pub(crate) fn spawn_supervisor_group(
        &self,
        strategy: RestartStrategy,
        specs: &[(SlotId, i64)],
        max_restarts: u32,
    ) -> (SupervisorGroupId, Vec<ActorId>) {
        let gid = SupervisorGroupId(self.next_sup_group.fetch_add(1, Ordering::Relaxed));
        let mut children = Vec::with_capacity(specs.len());
        let mut pids = Vec::with_capacity(specs.len());

        for &(slot_id, init_state) in specs {
            let pid = match strategy {
                RestartStrategy::OneForOne => self.spawn_internal(
                    slot_id,
                    init_state,
                    None,
                    Some(SupervisorPolicy {
                        restart_slot: slot_id,
                        init_state,
                        max_restarts,
                        restarts: 0,
                    }),
                    Some(gid),
                ),
                RestartStrategy::OneForAll | RestartStrategy::RestForOne => {
                    self.spawn_internal(slot_id, init_state, None, None, Some(gid))
                }
            };
            children.push((pid, slot_id, init_state));
            pids.push(pid);
        }

        self.sup_groups.lock().unwrap().insert(
            gid,
            SupervisorGroup {
                strategy,
                children,
                max_restarts,
                restarts: 0,
            },
        );
        (gid, pids)
    }
    fn down_message(pid: ActorId) -> i64 {
        -(pid.0 as i64)
    }

    fn quality(&self, slot_id: SlotId) -> CoatQuality {
        self.engine.lock().unwrap().quality(slot_id)
    }

    fn matches_active_key(&self, slot_id: SlotId, expected: SlotKey) -> bool {
        self.engine
            .lock()
            .unwrap()
            .active_key(slot_id)
            .is_some_and(|k| k == expected)
    }

    fn manifest(&self) -> Option<SlabManifest> {
        self.engine.lock().unwrap().manifest().cloned()
    }

    fn set_manifest(&self, manifest: &SlabManifest) -> io::Result<()> {
        self.engine.lock().unwrap().set_manifest(manifest)
    }

    fn invalidate_slot(&self, slot_id: SlotId) -> io::Result<Vec<SlotId>> {
        self.engine.lock().unwrap().invalidate(slot_id)
    }

    fn transitive_rev_deps(&self, slot_id: SlotId) -> Vec<SlotId> {
        self.engine.lock().unwrap().transitive_rev_deps(slot_id)
    }

    fn paint_actor_ir(
        &self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        ir: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        let reduced = inject_reductions(ir, 1);
        self.engine
            .lock()
            .unwrap()
            .paint_tiered(slot_id, key, quality, &reduced)
    }

    fn repaint_actor_ir(
        &self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        ir: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        let reduced = inject_reductions(ir, 1);
        self.engine
            .lock()
            .unwrap()
            .paint_tiered_force(slot_id, key, quality, &reduced)
    }

    fn paint_yarv_actor(
        &self,
        slot_id: SlotId,
        ns: &str,
        yarv_text: &str,
        epoch: u64,
        quality: CoatQuality,
    ) -> Result<PaintOutcome, String> {
        let iseq = parse_yarv_text(yarv_text).map_err(|e| format!("{e:?}"))?;
        let cat = mri_catalog()?;
        let ir = compile_yarv_with_runtime(&iseq, cat).map_err(|e| format!("{e:?}"))?;
        let key = SlotKey::from_parts(ns, yarv_text.as_bytes(), epoch);
        self.paint_actor_ir(slot_id, key, quality, &ir)
            .map_err(|e| e.to_string())
    }

    fn paint_zend_actor(
        &self,
        slot_id: SlotId,
        ns: &str,
        zend_text: &str,
        epoch: u64,
        quality: CoatQuality,
    ) -> Result<PaintOutcome, String> {
        let op_array = parse_zend_text(zend_text).map_err(|e| format!("{e:?}"))?;
        let cat = zend_catalog()?;
        let ir = compile_zend_with_runtime(&op_array, cat).map_err(|e| format!("{e:?}"))?;
        let key = SlotKey::from_parts(ns, zend_text.as_bytes(), epoch);
        self.paint_actor_ir(slot_id, key, quality, &ir)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn spawn(&self, slot_id: SlotId, init_state: i64) -> ActorId {
        self.spawn_internal(slot_id, init_state, None, None, None)
    }

    fn spawn_with_budget(
        &self,
        slot_id: SlotId,
        init_state: i64,
        max_total_reductions: Option<u64>,
    ) -> ActorId {
        self.spawn_internal(slot_id, init_state, max_total_reductions, None, None)
    }

    fn spawn_supervised(&self, slot_id: SlotId, init_state: i64, max_restarts: u32) -> ActorId {
        self.spawn_internal(
            slot_id,
            init_state,
            None,
            Some(SupervisorPolicy {
                restart_slot: slot_id,
                init_state,
                max_restarts,
                restarts: 0,
            }),
            None,
        )
    }

    fn spawn_internal(
        &self,
        slot_id: SlotId,
        init_state: i64,
        max_total_reductions: Option<u64>,
        supervisor: Option<SupervisorPolicy>,
        sup_group: Option<SupervisorGroupId>,
    ) -> ActorId {
        let pid = ActorId(self.next_pid.fetch_add(1, Ordering::Relaxed));
        let cold = if supervisor.is_some() || sup_group.is_some() {
            let mut c = ActorCold::new();
            c.supervisor = supervisor;
            c.sup_group = sup_group;
            Some(Box::new(c))
        } else {
            None
        };
        let actor = Arc::new(Mutex::new(Actor {
            slot_id,
            state: init_state,
            heap: ActorHeap::with_max_objects(self.max_heap_objects.load(Ordering::Relaxed)),
            gc_threshold: 128,
            mailbox: VecDeque::new(),
            max_mailbox_size: DEFAULT_MAX_MAILBOX_SIZE,
            status: ActorStatus::Waiting,
            killed: Arc::new(AtomicBool::new(false)),
            max_total_reductions,
            used_reductions: 0,
            trap_exit: false,
            wait_seq: 0,
            cold,
        }));
        self.actors.insert(pid, actor);
        self.metrics.spawned.fetch_add(1, Ordering::Relaxed);
        pid
    }

    pub(crate) fn monitor_structured(&self, watcher: ActorId, target: ActorId) -> bool {
        self.monitor_internal(watcher, target, true)
    }

    fn monitor_internal(&self, watcher: ActorId, target: ActorId, structured: bool) -> bool {
        if target.is_remote() {
            if self.dist.send_monitor(watcher, target, structured) {
                return true;
            }
            if structured {
                let _ = self.send_detached(
                    target,
                    watcher,
                    Self::structured_down_message(target, ExitReason::NoConnection),
                );
            } else {
                let _ = self.send(target, watcher, Self::down_message(target));
            }
            return false;
        }
        let target_arc = self.actors.get(target);
        let Some(arc) = target_arc else {
            if structured {
                let _ = self.send_detached(
                    target,
                    watcher,
                    Self::structured_down_message(target, ExitReason::Crashed(-1)),
                );
            } else {
                let _ = self.send(target, watcher, Self::down_message(target));
            }
            return false;
        };
        let mut guard = arc.lock().unwrap();
        if let ActorStatus::Dead(reason) = guard.status {
            drop(guard);
            if structured {
                let _ = self.send_detached(
                    target,
                    watcher,
                    Self::structured_down_message(target, reason),
                );
            } else {
                let _ = self.send(target, watcher, Self::down_message(target));
            }
            return true;
        }
        guard.cold_mut().monitors.push(MonitorEntry {
            watcher,
            structured,
        });
        true
    }

    fn exit_reason_code(reason: ExitReason) -> i64 {
        match reason {
            ExitReason::Normal => 0,
            ExitReason::Killed => -9,
            ExitReason::ReductionLimit => -10,
            ExitReason::NoConnection => -11,
            ExitReason::Crashed(c) => c,
        }
    }

    fn exit_reason_from_code(code: i64) -> ExitReason {
        match code {
            0 => ExitReason::Normal,
            -9 => ExitReason::Killed,
            -10 => ExitReason::ReductionLimit,
            -11 => ExitReason::NoConnection,
            other => ExitReason::Crashed(other),
        }
    }

    fn structured_down_message_code(dead_pid: ActorId, code: i64) -> DetachedValue {
        DetachedValue::Array(vec![
            DetachedValue::Str("DOWN".to_string()),
            DetachedValue::Imm(RedValue::from_pid(dead_pid.0).0),
            DetachedValue::Imm(RedValue::from_int(code).0),
        ])
    }

    fn structured_down_message(dead_pid: ActorId, reason: ExitReason) -> DetachedValue {
        Self::structured_down_message_code(dead_pid, Self::exit_reason_code(reason))
    }

    fn notify_monitors(&self, dead_pid: ActorId, reason: ExitReason, monitors: Vec<MonitorEntry>) {
        let code = Self::exit_reason_code(reason);
        for m in monitors {
            if m.watcher.is_remote() {
                let _ = self
                    .dist
                    .send_down_notify(m.watcher, dead_pid, code, m.structured);
            } else if m.structured {
                let _ = self.send_detached(
                    dead_pid,
                    m.watcher,
                    Self::structured_down_message_code(dead_pid, code),
                );
            } else {
                let _ = self.send(dead_pid, m.watcher, Self::down_message(dead_pid));
            }
        }
    }

    pub(crate) fn deliver_remote_message(
        &self,
        from: ActorId,
        to: ActorId,
        payload: DetachedValue,
    ) {
        let _ = self.send_detached(from, to, payload);
    }

    pub(crate) fn register_remote_monitor(
        &self,
        peer_slot: u32,
        watcher_local: u32,
        target_local: u32,
        structured: bool,
    ) {
        let watcher = ActorId::remote(peer_slot, watcher_local);
        let target = ActorId::local(target_local);
        let target_arc = self.actors.get(target);
        let Some(arc) = target_arc else {
            let _ = self.dist.send_down_notify(
                watcher,
                target,
                Self::exit_reason_code(ExitReason::Crashed(-1)),
                structured,
            );
            return;
        };
        let mut guard = arc.lock().unwrap();
        if let ActorStatus::Dead(reason) = guard.status {
            drop(guard);
            let _ = self.dist.send_down_notify(
                watcher,
                target,
                Self::exit_reason_code(reason),
                structured,
            );
            return;
        }
        guard.cold_mut().monitors.push(MonitorEntry {
            watcher,
            structured,
        });
    }

    pub(crate) fn deliver_remote_down(
        &self,
        watcher_local: u32,
        dead_remote: ActorId,
        reason_code: i64,
        structured: bool,
    ) {
        let watcher = ActorId::local(watcher_local);
        if structured {
            let _ = self.send_detached(
                dead_remote,
                watcher,
                Self::structured_down_message_code(dead_remote, reason_code),
            );
        } else {
            let _ = self.send(dead_remote, watcher, Self::down_message(dead_remote));
        }
    }

    pub(crate) fn register_remote_link(
        &self,
        peer_slot: u32,
        remote_a_local: u32,
        target_b_local: u32,
    ) {
        let remote_a = ActorId::remote(peer_slot, remote_a_local);
        let b = ActorId::local(target_b_local);
        let target_arc = self.actors.get(b);
        let Some(arc) = target_arc else {
            let _ = self.dist.send_exit_signal(
                b,
                remote_a,
                Self::exit_reason_code(ExitReason::Crashed(-1)),
            );
            return;
        };
        let mut guard = arc.lock().unwrap();
        if let ActorStatus::Dead(reason) = guard.status {
            drop(guard);
            let _ = self
                .dist
                .send_exit_signal(b, remote_a, Self::exit_reason_code(reason));
            return;
        }
        guard.cold_mut().links.insert(remote_a);
        drop(guard);
        self.dist.add_remote_link(peer_slot, b, remote_a_local);
    }

    pub(crate) fn deliver_remote_exit(
        &self,
        dead_remote: ActorId,
        target_local: u32,
        reason_code: i64,
    ) {
        self.deliver_exit_signal(
            dead_remote,
            Self::exit_reason_from_code(reason_code),
            ActorId::local(target_local),
        );
    }

    fn exit_message(dead_pid: ActorId, reason: ExitReason) -> DetachedValue {
        DetachedValue::Array(vec![
            DetachedValue::Str("EXIT".to_string()),
            DetachedValue::Imm(RedValue::from_pid(dead_pid.0).0),
            DetachedValue::Imm(RedValue::from_int(Self::exit_reason_code(reason)).0),
        ])
    }

    fn deliver_exit_signal(&self, dead_pid: ActorId, reason: ExitReason, target: ActorId) {
        if target.is_remote() {
            let _ = self
                .dist
                .send_exit_signal(dead_pid, target, Self::exit_reason_code(reason));
            return;
        }
        let target_arc = self.actors.get(target);
        let Some(arc) = target_arc else {
            return;
        };
        let trap = {
            let mut actor = arc.lock().unwrap();
            if let Some(c) = actor.cold.as_mut() {
                c.links.remove(&dead_pid);
            }
            if matches!(actor.status, ActorStatus::Dead(_)) {
                return;
            }
            actor.trap_exit
        };
        if trap {
            let _ = self.send_detached(dead_pid, target, Self::exit_message(dead_pid, reason));
        } else {
            let _ = self.kill(target);
        }
    }

    fn notify_links(&self, dead_pid: ActorId, reason: ExitReason, links: HashSet<ActorId>) {
        for peer in links {
            self.deliver_exit_signal(dead_pid, reason, peer);
        }
    }

    pub fn set_trap_exit(&self, pid: ActorId, enabled: bool) -> bool {
        let Some(arc) = self.actors.get(pid) else {
            return false;
        };
        let mut actor = arc.lock().unwrap();
        if matches!(actor.status, ActorStatus::Dead(_)) {
            return false;
        }
        actor.trap_exit = enabled;
        true
    }

    pub fn set_max_mailbox(&self, pid: ActorId, cap: usize) -> bool {
        let Some(arc) = self.actors.get(pid) else {
            return false;
        };
        let mut actor = arc.lock().unwrap();
        if matches!(actor.status, ActorStatus::Dead(_)) {
            return false;
        }
        actor.max_mailbox_size = cap.max(1);
        true
    }

    pub fn link(&self, a: ActorId, b: ActorId) -> bool {
        if a == b {
            return true;
        }
        if !a.is_remote() && b.is_remote() {
            let Some(arc_a) = self.actors.get(a) else {
                let _ = self.dist.send_exit_signal(
                    a,
                    b,
                    Self::exit_reason_code(ExitReason::Crashed(-1)),
                );
                return false;
            };
            {
                let mut ga = arc_a.lock().unwrap();
                if let ActorStatus::Dead(ra) = ga.status {
                    drop(ga);
                    let _ = self.dist.send_exit_signal(a, b, Self::exit_reason_code(ra));
                    return false;
                }
                ga.cold_mut().links.insert(b);
            }
            if !self.dist.send_link(a, b) {
                {
                    let mut ga = arc_a.lock().unwrap();
                    if let Some(c) = ga.cold.as_mut() {
                        c.links.remove(&b);
                    }
                }
                self.deliver_exit_signal(b, ExitReason::NoConnection, a);
                return false;
            }
            return true;
        }
        if a.is_remote() && !b.is_remote() {
            return self.link(b, a);
        }
        let arc_a = self.actors.get(a);
        let arc_b = self.actors.get(b);
        let (arc_a, arc_b) = match (arc_a, arc_b) {
            (Some(a_arc), Some(b_arc)) => (a_arc, b_arc),
            (Some(_), None) => {
                self.deliver_exit_signal(b, ExitReason::Crashed(-1), a);
                return false;
            }
            (None, Some(_)) => {
                self.deliver_exit_signal(a, ExitReason::Crashed(-1), b);
                return false;
            }
            (None, None) => return false,
        };

        enum LinkOutcome {
            Linked,
            ADead(ExitReason),
            BDead(ExitReason),
            BothDead,
        }

        let outcome = {
            let (first, second, a_is_first) = if a.0 < b.0 {
                (&arc_a, &arc_b, true)
            } else {
                (&arc_b, &arc_a, false)
            };
            let mut g1 = first.lock().unwrap();
            let mut g2 = second.lock().unwrap();
            let (ga, gb) = if a_is_first {
                (&mut *g1, &mut *g2)
            } else {
                (&mut *g2, &mut *g1)
            };
            match (ga.status, gb.status) {
                (ActorStatus::Dead(ra), ActorStatus::Dead(_rb)) => {
                    let _ = ra;
                    LinkOutcome::BothDead
                }
                (ActorStatus::Dead(ra), _) => LinkOutcome::ADead(ra),
                (_, ActorStatus::Dead(rb)) => LinkOutcome::BDead(rb),
                _ => {
                    ga.cold_mut().links.insert(b);
                    gb.cold_mut().links.insert(a);
                    LinkOutcome::Linked
                }
            }
        };

        match outcome {
            LinkOutcome::Linked => true,
            LinkOutcome::ADead(ra) => {
                self.deliver_exit_signal(a, ra, b);
                false
            }
            LinkOutcome::BDead(rb) => {
                self.deliver_exit_signal(b, rb, a);
                false
            }
            LinkOutcome::BothDead => false,
        }
    }

    pub fn send(&self, from: ActorId, to: ActorId, value: i64) -> bool {
        self.send_detached(from, to, DetachedValue::Imm(value))
    }

    pub(crate) fn deliver_receive_timeout(&self, pid: ActorId, wait_seq: u64) {
        let target_arc = self.actors.get(pid);
        let Some(arc) = target_arc else {
            return;
        };

        let wake_mode = {
            let mut actor = arc.lock().unwrap();
            if actor.status != ActorStatus::WaitingReceive || actor.killed.load(Ordering::Acquire) {
                return;
            }
            let Some(cold) = actor.cold.as_mut() else {
                return;
            };
            if cold.coro_wait.as_ref().is_none_or(|w| w.wait_seq != wait_seq) {
                return;
            }
            let wait = cold.coro_wait.take().unwrap();
            cold.pending_resume = Some((
                wait.frame,
                ActorMessage {
                    from: ActorId(0),
                    payload: DetachedValue::Imm(RED_NIL),
                },
            ));
            actor.status = ActorStatus::Runnable;
            wait.has_timeout_token
        };

        if wake_mode {
            self.push_run_queue_existing_token(pid);
        } else {
            self.enqueue_runnable(pid);
        }
    }

    pub fn send_detached(&self, from: ActorId, to: ActorId, payload: DetachedValue) -> bool {
        if to.is_remote() {
            let ok = self.dist.send_remote(from, to, &payload);
            if ok {
                self.metrics.messages_sent.fetch_add(1, Ordering::Relaxed);
            }
            return ok;
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum EnqueueAction {
            None,
            NewToken,
            ReuseToken,
        }

        let target_arc = self.actors.get(to);
        let Some(arc) = target_arc else {
            return false;
        };

        let action = {
            let mut actor = arc.lock().unwrap();
            if matches!(actor.status, ActorStatus::Dead(_)) || actor.killed.load(Ordering::Acquire)
            {
                return false;
            }
            if actor.mailbox.len() >= actor.max_mailbox_size {
                drop(actor);
                self.metrics.mailbox_drops.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            actor.mailbox.push_back(ActorMessage { from, payload });
            if actor.status == ActorStatus::Waiting {
                actor.status = ActorStatus::Runnable;
                EnqueueAction::NewToken
            } else if actor.status == ActorStatus::WaitingReceive {
                let matches = actor
                    .cold
                    .as_ref()
                    .and_then(|c| c.coro_wait.as_ref())
                    .is_some_and(|w| w.filter.matches(&actor.mailbox.back().unwrap().payload));
                if matches {
                    let msg = actor.mailbox.pop_back().unwrap();
                    let cold = actor.cold_mut();
                    let wait = cold.coro_wait.take().unwrap();
                    cold.pending_resume = Some((wait.frame, msg));
                    actor.status = ActorStatus::Runnable;
                    if wait.has_timeout_token {
                        EnqueueAction::ReuseToken
                    } else {
                        EnqueueAction::NewToken
                    }
                } else {
                    EnqueueAction::None
                }
            } else {
                EnqueueAction::None
            }
        };

        self.metrics.messages_sent.fetch_add(1, Ordering::Relaxed);
        match action {
            EnqueueAction::None => {}
            EnqueueAction::NewToken => self.enqueue_runnable(to),
            EnqueueAction::ReuseToken => self.push_run_queue_existing_token(to),
        }
        true
    }

    pub fn kill(&self, pid: ActorId) -> bool {
        let target_arc = self.actors.get(pid);
        let Some(arc) = target_arc else {
            return false;
        };

        let (monitors_to_notify, links_to_notify, release_token) = {
            let mut actor = arc.lock().unwrap();
            if matches!(actor.status, ActorStatus::Dead(_)) {
                return false;
            }
            actor.killed.store(true, Ordering::Release);
            if matches!(
                actor.status,
                ActorStatus::Waiting | ActorStatus::WaitingReceive
            ) {
                let release_token = actor.clear_coro_state();
                actor.status = ActorStatus::Dead(ExitReason::Killed);
                actor.heap.clear();
                actor.mailbox.clear();
                let (monitors, links) = actor.take_monitors_and_links();
                (monitors, links, release_token)
            } else {
                return true;
            }
        };

        self.reactor.close_for_owner(pid);
        self.unregister_pid(pid);
        self.notify_monitors(pid, ExitReason::Killed, monitors_to_notify);
        self.notify_links(pid, ExitReason::Killed, links_to_notify);
        if release_token {
            self.mark_turn_finished_no_requeue();
        }
        true
    }

    pub fn actor_state(&self, pid: ActorId) -> Option<i64> {
        let arc = self.actors.get(pid)?;
        let val = arc.lock().unwrap().state;
        Some(val)
    }

    pub fn actor_detached_state(&self, pid: ActorId) -> Option<DetachedValue> {
        let arc = self.actors.get(pid)?;
        let actor = arc.lock().unwrap();
        let val = RedValue(actor.state);
        actor
            .heap
            .detach(val)
            .ok()
            .or(Some(DetachedValue::Imm(RED_NIL)))
    }

    pub fn actor_heap_object_count(&self, pid: ActorId) -> Option<usize> {
        let arc = self.actors.get(pid)?;
        let cnt = arc.lock().unwrap().heap.object_count();
        Some(cnt)
    }

    pub fn actor_status(&self, pid: ActorId) -> Option<ActorStatus> {
        let arc = self.actors.get(pid)?;
        let st = arc.lock().unwrap().status;
        Some(st)
    }

    pub fn actor_last_crash(&self, pid: ActorId) -> Option<ActorCrashInfo> {
        let arc = self.actors.get(pid)?;
        let actor = arc.lock().unwrap();
        actor.cold.as_ref().and_then(|c| c.last_crash.clone())
    }

    pub fn actor_reductions(&self, pid: ActorId) -> Option<u64> {
        let arc = self.actors.get(pid)?;
        let r = arc.lock().unwrap().used_reductions;
        Some(r)
    }

    pub fn metrics(&self) -> ActorMetrics {
        self.metrics.snapshot()
    }

    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.idle_lock.lock().unwrap();
        while self.pending_turns.load(Ordering::Acquire) > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let wait_dur = deadline - now;
            let (g, res) = self.idle_cv.wait_timeout(guard, wait_dur).unwrap();
            guard = g;
            if res.timed_out() && self.pending_turns.load(Ordering::Acquire) > 0 {
                return false;
            }
        }
        true
    }

    fn enqueue_runnable(&self, pid: ActorId) {
        self.pending_turns.fetch_add(1, Ordering::AcqRel);
        self.run_queues.push(pid);
    }

    fn push_run_queue_existing_token(&self, pid: ActorId) {
        self.run_queues.push(pid);
    }

    fn mark_turn_finished_no_requeue(&self) {
        if self.pending_turns.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _g = self.idle_lock.lock().unwrap();
            self.idle_cv.notify_all();
        }
    }

    fn worker_loop(&self, worker_idx: usize) {
        WORKER_IDX.with(|c| c.set(Some(worker_idx)));
        loop {
            let Some(pid) = self.run_queues.pop_or_park(worker_idx, &self.shutdown) else {
                return;
            };
            self.execute_one_turn(pid, 0);
        }
    }

    fn dirty_worker_loop(&self) {
        loop {
            let next = {
                let mut dq = self.dirty_queue.lock().unwrap();
                loop {
                    if let Some(job) = dq.pop_front() {
                        break Some(job);
                    }
                    if self.shutdown.load(Ordering::Acquire) {
                        break None;
                    }
                    dq = self.dirty_cv.wait(dq).unwrap();
                }
            };

            let Some(job) = next else {
                return;
            };

            let out = match job.kind {
                DirtyJobKind::Nif { nif_name, args } => self.nifs.call_sync(&nif_name, &args),
                DirtyJobKind::Port {
                    pool,
                    op,
                    payload,
                    timeout_ms,
                } => self.port_call_sync(
                    &pool,
                    &op,
                    &payload,
                    if timeout_ms == 0 {
                        None
                    } else {
                        Some(timeout_ms)
                    },
                ),
            };
            let out = match out {
                Ok(d) => d,
                Err(msg) => nif_error_map(msg),
            };
            let payload = match job.reply_tag {
                Some(tag) => DetachedValue::Array(vec![tag, out]),
                None => out,
            };
            let _ = self.send_detached(ActorId(0), job.reply_to, payload);
            self.mark_turn_finished_no_requeue();
        }
    }

    fn execute_one_turn(&self, pid: ActorId, yield_depth: u8) {
        let actor_arc = self.actors.get(pid);
        let Some(arc) = actor_arc else {
            self.mark_turn_finished_no_requeue();
            return;
        };

        enum Prep {
            Run {
                slot_id: SlotId,
                state: i64,
                msg: ActorMessage,
                resume_frame: Option<RedValue>,
                heap: ActorHeap,
                gc_threshold: usize,
                killed: Arc<AtomicBool>,
                max_total_reductions: Option<u64>,
                used_reductions: u64,
            },
            KilledInQueue(Vec<MonitorEntry>),
            EmptyMailbox,
        }

        let prep = {
            let mut actor = arc.lock().unwrap();
            if actor.killed.load(Ordering::Acquire) {
                actor.status = ActorStatus::Dead(ExitReason::Killed);
                actor.heap.clear();
                actor.mailbox.clear();
                let _ = actor.clear_coro_state();
                Prep::KilledInQueue(actor.take_monitors())
            } else if let Some((frame, msg)) = actor.cold.as_mut().and_then(|c| c.pending_resume.take()) {
                actor.status = ActorStatus::Running;
                Prep::Run {
                    slot_id: actor.slot_id,
                    state: actor.state,
                    msg,
                    resume_frame: Some(frame),
                    heap: std::mem::take(&mut actor.heap),
                    gc_threshold: actor.gc_threshold,
                    killed: Arc::clone(&actor.killed),
                    max_total_reductions: actor.max_total_reductions,
                    used_reductions: actor.used_reductions,
                }
            } else if let Some(msg) = actor.mailbox.pop_front() {
                actor.status = ActorStatus::Running;
                Prep::Run {
                    slot_id: actor.slot_id,
                    state: actor.state,
                    msg,
                    resume_frame: None,
                    heap: std::mem::take(&mut actor.heap),
                    gc_threshold: actor.gc_threshold,
                    killed: Arc::clone(&actor.killed),
                    max_total_reductions: actor.max_total_reductions,
                    used_reductions: actor.used_reductions,
                }
            } else {
                actor.status = ActorStatus::Waiting;
                Prep::EmptyMailbox
            }
        };

        match prep {
            Prep::EmptyMailbox => {
                self.mark_turn_finished_no_requeue();
            }
            Prep::KilledInQueue(monitors) => {
                self.reactor.close_for_owner(pid);
                self.unregister_pid(pid);
                self.notify_monitors(pid, ExitReason::Killed, monitors);
                self.mark_turn_finished_no_requeue();
            }
            Prep::Run {
                slot_id,
                mut state,
                msg,
                resume_frame,
                heap,
                gc_threshold,
                killed,
                max_total_reductions,
                used_reductions,
            } => {
                let dispatch_snapshot = Arc::clone(&self.dispatch_table.lock().unwrap());
                let slot_debug_snapshot = Arc::clone(&self.slot_debug.lock().unwrap());
                let mut ectx = ActorExecCtx {
                    system: self,
                    pid,
                    heap,
                    arg_stack: Vec::new(),
                    block_stack: Vec::new(),
                    killed: Arc::clone(&killed),
                    max_total_reductions,
                    used_reductions,
                    crashed: None,
                    crash_info: None,
                    call_stack: vec![(slot_id, 0)],
                    current_slot: slot_id,
                    current_line: 0,
                    dispatch_snapshot,
                    slot_debug_snapshot,
                    yield_depth,
                    rescue_depth: 0,
                    exception_pending: None,
                    resume_frame,
                    suspended: None,
                };

                let slice_budget = self.reductions_per_slice as i64;
                let mut ctx = VmContext {
                    dispatch_base: self.dispatch_base as *const AtomicUsize,
                    rt_helpers: self.rt_helpers as *const usize,
                    interp_hits: 0,
                    fallback_value: ACTOR_ABORT_SENTINEL,
                    deopt_trampoline: default_interpreter_trampoline as *const () as usize,
                    self_val: msg.from.0 as i64,
                    runtime_data: (&mut ectx as *mut ActorExecCtx) as *mut c_void,
                    reductions: slice_budget,
                    yield_trampoline: actor_yield_trampoline as *const () as usize,
                };
                let attach_res = ectx.heap.attach(msg.payload);
                let res = match attach_res {
                    Ok(msg_rv) if (slot_id as usize) < self.max_slots => unsafe {
                        let base = self.dispatch_base as *const AtomicUsize;
                        let addr = (*base.add(slot_id as usize)).load(Ordering::Acquire);
                        let fn_ptr = core::mem::transmute::<usize, SlotFn>(addr);
                        fn_ptr(&mut ctx as *mut VmContext, state, msg_rv.0)
                    },
                    Err(_) => {
                        ectx.crash_info = Some(ActorCrashInfo {
                            code: -3,
                            kind: "HeapLimitExceeded".to_string(),
                            message: format!(
                                "actor heap limit exceeded ({} / {} objects)",
                                ectx.heap.object_count(),
                                ectx.heap.max_objects()
                            ),
                            backtrace: build_backtrace(&ectx),
                        });
                        ectx.crashed = Some(ExitReason::Crashed(-3));
                        ACTOR_ABORT_SENTINEL
                    }
                    _ => ACTOR_ABORT_SENTINEL,
                };

                let tail_spent = slice_budget.saturating_sub(ctx.reductions).max(0) as u64;
                let total_used = ectx.used_reductions.saturating_add(tail_spent);

                let (mut fail_reason, mut res) = if let Some(r) = ectx.crashed {
                    (Some(r), ACTOR_ABORT_SENTINEL)
                } else if ectx.killed.load(Ordering::Acquire) {
                    (Some(ExitReason::Killed), ACTOR_ABORT_SENTINEL)
                } else if res == ACTOR_ABORT_SENTINEL {
                    (Some(ExitReason::Crashed(-1)), ACTOR_ABORT_SENTINEL)
                } else if ectx.exception_pending.is_some() {
                    (Some(ExitReason::Crashed(-20)), ACTOR_ABORT_SENTINEL)
                } else {
                    (None, res)
                };
                let _ = &mut fail_reason;

                let mut next_gc_threshold = gc_threshold;
                let mut suspended_req = ectx.suspended.take();
                if fail_reason.is_none() {
                    if let Some(susp) = suspended_req.as_mut() {
                        let obj_cnt = ectx.heap.object_count();
                        if obj_cnt >= gc_threshold {
                            let mut roots = [RedValue(state), susp.frame];
                            let reclaimed = ectx.heap.collect_garbage_roots(&mut roots);
                            state = roots[0].0;
                            susp.frame = roots[1];
                            next_gc_threshold = ectx
                                .heap
                                .object_count()
                                .saturating_mul(2)
                                .clamp(128, 32_768);
                            self.metrics.gc_collections.fetch_add(1, Ordering::Relaxed);
                            self.metrics
                                .gc_objects_reclaimed
                                .fetch_add(reclaimed as u64, Ordering::Relaxed);
                        }
                    } else {
                        let obj_cnt = ectx.heap.object_count();
                        if !RedValue(res).is_heap_handle() {
                            if obj_cnt > 0 {
                                let (nr, reclaimed) = ectx.heap.collect_garbage(RedValue(res));
                                res = nr.0;
                                self.metrics.gc_collections.fetch_add(1, Ordering::Relaxed);
                                self.metrics
                                    .gc_objects_reclaimed
                                    .fetch_add(reclaimed as u64, Ordering::Relaxed);
                            }
                            next_gc_threshold = 128;
                        } else if obj_cnt >= gc_threshold {
                            let (nr, reclaimed) = ectx.heap.collect_garbage(RedValue(res));
                            res = nr.0;
                            next_gc_threshold = ectx
                                .heap
                                .object_count()
                                .saturating_mul(2)
                                .clamp(128, 32_768);
                            self.metrics.gc_collections.fetch_add(1, Ordering::Relaxed);
                            self.metrics
                                .gc_objects_reclaimed
                                .fetch_add(reclaimed as u64, Ordering::Relaxed);
                        }
                    }
                }

                self.metrics
                    .messages_processed
                    .fetch_add(1, Ordering::Relaxed);

                enum NextStep {
                    RequeueSameTurn,
                    Idle,
                    ParkedReceive {
                        timeout_ms: Option<u64>,
                        wait_seq: u64,
                    },
                    Dead(ExitReason, Vec<MonitorEntry>, HashSet<ActorId>),
                    GroupCrash {
                        gid: SupervisorGroupId,
                        reason: ExitReason,
                    },
                }

                let next_step = {
                    let mut actor = arc.lock().unwrap();
                    actor.used_reductions = total_used;

                    if let Some(reason) = fail_reason {
                        self.metrics.crashes.fetch_add(1, Ordering::Relaxed);
                        actor.heap.clear();
                        let _ = actor.clear_coro_state();
                        let group_gid = if reason != ExitReason::Killed {
                            actor
                                .cold
                                .as_ref()
                                .and_then(|c| c.sup_group)
                                .filter(|gid| {
                                    self.sup_groups.lock().unwrap().get(gid).is_some_and(|g| {
                                        matches!(
                                            g.strategy,
                                            RestartStrategy::OneForAll | RestartStrategy::RestForOne
                                        )
                                    })
                                })
                        } else {
                            None
                        };
                        if let Some(gid) = group_gid {
                            NextStep::GroupCrash { gid, reason }
                        } else {
                            let can_restart = reason != ExitReason::Killed
                                && actor
                                    .cold
                                    .as_ref()
                                    .and_then(|c| c.supervisor.as_ref())
                                    .is_some_and(|s| s.restarts < s.max_restarts);
                            if can_restart {
                                let (restart_slot, init_state) = {
                                    let sup = actor.cold_mut().supervisor.as_mut().unwrap();
                                    sup.restarts += 1;
                                    (sup.restart_slot, sup.init_state)
                                };
                                actor.slot_id = restart_slot;
                                actor.state = init_state;
                                self.metrics
                                    .supervisor_restarts
                                    .fetch_add(1, Ordering::Relaxed);
                                if !actor.mailbox.is_empty() {
                                    actor.status = ActorStatus::Runnable;
                                    NextStep::RequeueSameTurn
                                } else {
                                    actor.status = ActorStatus::Waiting;
                                    NextStep::Idle
                                }
                            } else {
                                actor.status = ActorStatus::Dead(reason);
                                actor.mailbox.clear();
                                if let ExitReason::Crashed(code) = reason {
                                    let info = ectx.crash_info.take().unwrap_or_else(|| {
                                        let kind = match code {
                                            -3 => "HeapLimitExceeded",
                                            -20 => "UncaughtException",
                                            _ => "ActorCrash",
                                        };
                                        ActorCrashInfo {
                                            code,
                                            kind: kind.to_string(),
                                            message: format!("actor crashed with exit code {code}"),
                                            backtrace: build_backtrace(&ectx),
                                        }
                                    });
                                    actor.cold_mut().last_crash = Some(info);
                                }
                                let (monitors, links) = actor.take_monitors_and_links();
                                NextStep::Dead(reason, monitors, links)
                            }
                        }
                    } else if let Some(susp) = suspended_req.take() {
                        actor.state = state;
                        actor.heap = ectx.heap;
                        actor.gc_threshold = next_gc_threshold;
                        if actor.killed.load(Ordering::Acquire) {
                            actor.status = ActorStatus::Dead(ExitReason::Killed);
                            actor.heap.clear();
                            actor.mailbox.clear();
                            let _ = actor.clear_coro_state();
                            let (monitors, links) = actor.take_monitors_and_links();
                            NextStep::Dead(ExitReason::Killed, monitors, links)
                        } else if let Some(idx) = actor
                            .mailbox
                            .iter()
                            .position(|m| susp.filter.matches(&m.payload))
                        {
                            let matched = actor.mailbox.remove(idx).unwrap();
                            actor.cold_mut().pending_resume = Some((susp.frame, matched));
                            actor.status = ActorStatus::Runnable;
                            NextStep::RequeueSameTurn
                        } else {
                            actor.wait_seq = actor.wait_seq.wrapping_add(1);
                            let wait_seq = actor.wait_seq;
                            let has_timeout_token = susp.timeout_ms.is_some();
                            actor.cold_mut().coro_wait = Some(CoroWait {
                                frame: susp.frame,
                                filter: susp.filter,
                                wait_seq,
                                has_timeout_token,
                            });
                            actor.status = ActorStatus::WaitingReceive;
                            NextStep::ParkedReceive {
                                timeout_ms: susp.timeout_ms,
                                wait_seq,
                            }
                        }
                    } else {
                        actor.state = res;
                        actor.heap = ectx.heap;
                        actor.gc_threshold = next_gc_threshold;
                        if !actor.mailbox.is_empty() {
                            actor.status = ActorStatus::Runnable;
                            NextStep::RequeueSameTurn
                        } else {
                            actor.status = ActorStatus::Waiting;
                            NextStep::Idle
                        }
                    }
                };

                match next_step {
                    NextStep::RequeueSameTurn => {
                        self.push_run_queue_existing_token(pid);
                    }
                    NextStep::Idle => {
                        self.mark_turn_finished_no_requeue();
                    }
                    NextStep::ParkedReceive {
                        timeout_ms,
                        wait_seq,
                    } => {
                        if let Some(ms) = timeout_ms {
                            self.reactor.schedule_receive_timeout(
                                pid,
                                wait_seq,
                                Duration::from_millis(ms),
                            );
                        } else {
                            self.mark_turn_finished_no_requeue();
                        }
                    }
                    NextStep::Dead(reason, monitors, links) => {
                        self.reactor.close_for_owner(pid);
                        self.unregister_pid(pid);
                        self.notify_monitors(pid, reason, monitors);
                        self.notify_links(pid, reason, links);
                        self.mark_turn_finished_no_requeue();
                    }
                    NextStep::GroupCrash { gid, reason } => {
                        self.handle_group_crash(gid, pid, reason);
                        self.mark_turn_finished_no_requeue();
                    }
                }
            }
        }
    }

    fn handle_group_crash(&self, gid: SupervisorGroupId, crashed_pid: ActorId, reason: ExitReason) {
        let decision = {
            let mut groups = self.sup_groups.lock().unwrap();
            let Some(group) = groups.get_mut(&gid) else {
                return;
            };
            let slice_start = if group.strategy == RestartStrategy::RestForOne {
                group
                    .children
                    .iter()
                    .position(|(p, _, _)| *p == crashed_pid)
                    .unwrap_or(0)
            } else {
                0
            };
            let affected = group.children[slice_start..].to_vec();
            if group.restarts < group.max_restarts {
                group.restarts += 1;
                Some((true, affected))
            } else {
                Some((false, affected))
            }
        };

        let Some((restart, children)) = decision else {
            return;
        };

        if restart {
            self.metrics
                .supervisor_restarts
                .fetch_add(1, Ordering::Relaxed);
            for (child_pid, spec_slot, spec_init) in children {
                self.reactor.close_for_owner(child_pid);
                let child_arc = self.actors.get(child_pid);
                let mut release_token = false;
                if let Some(arc) = child_arc {
                    let mut actor = arc.lock().unwrap();
                    release_token = actor.clear_coro_state();
                    actor.heap.clear();
                    actor.gc_threshold = 128;
                    actor.mailbox.clear();
                    actor.slot_id = spec_slot;
                    actor.state = spec_init;
                    actor.used_reductions = 0;
                    actor.killed.store(false, Ordering::Release);
                    if child_pid == crashed_pid || actor.status != ActorStatus::Runnable {
                        actor.status = ActorStatus::Waiting;
                    }
                }
                if release_token {
                    self.mark_turn_finished_no_requeue();
                }
            }
        } else {
            for (child_pid, _, _) in children {
                self.reactor.close_for_owner(child_pid);
                self.unregister_pid(child_pid);
                let child_arc = self.actors.get(child_pid);
                let mut release_token = false;
                let (monitors, links) = if let Some(arc) = child_arc {
                    let mut actor = arc.lock().unwrap();
                    if child_pid == crashed_pid || !matches!(actor.status, ActorStatus::Dead(_)) {
                        release_token = actor.clear_coro_state();
                        actor.status = ActorStatus::Dead(reason);
                        actor.heap.clear();
                        actor.mailbox.clear();
                        actor.take_monitors_and_links()
                    } else {
                        (Vec::new(), HashSet::new())
                    }
                } else {
                    (Vec::new(), HashSet::new())
                };
                if release_token {
                    self.mark_turn_finished_no_requeue();
                }
                self.notify_monitors(child_pid, reason, monitors);
                self.notify_links(child_pid, reason, links);
            }
        }
    }
}
