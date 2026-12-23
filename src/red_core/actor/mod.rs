mod helpers;
mod runtime;

pub(crate) use runtime::ActorSystemInner;
pub use helpers::{
    ACTOR_ABORT_SENTINEL,
    ACTOR_HELPER_SELF_PID,
    ACTOR_HELPER_SEND,
    ACTOR_HELPER_SPAWN,
    ACTOR_HELPER_HEAP_ALLOC,
    ACTOR_HELPER_HEAP_LOAD,
    ACTOR_HELPER_HEAP_STORE,
    ACTOR_HELPER_CRASH,
    ACTOR_HELPER_MRI_TO_ZEND,
    ACTOR_HELPER_ZEND_TO_MRI,
    ACTOR_HELPER_SEND_VAL,
    ACTOR_HELPER_STR_FROM_SYM,
    ACTOR_HELPER_STR_CONCAT,
    ACTOR_HELPER_STR_PUSH,
    ACTOR_HELPER_STR_LEN,
    ACTOR_HELPER_STR_FREEZE,
    ACTOR_HELPER_ARR_NEW,
    ACTOR_HELPER_ARR_PUSH,
    ACTOR_HELPER_ARR_GET,
    ACTOR_HELPER_PUSH_ARG,
    ACTOR_HELPER_ARR_SET,
    ACTOR_HELPER_ARR_LEN,
    ACTOR_HELPER_MAP_NEW,
    ACTOR_HELPER_MAP_GET,
    ACTOR_HELPER_MAP_SET,
    ACTOR_HELPER_MAP_LEN,
    ACTOR_HELPER_OBJ_NEW,
    ACTOR_HELPER_OBJ_GET_FIELD,
    ACTOR_HELPER_OBJ_SET_FIELD,
    ACTOR_HELPER_VAL_EQ,
    ACTOR_HELPER_TYPE_OF,
    ACTOR_HELPER_PHP_TRUTHY,
    ACTOR_HELPER_PHP_ADD,
    ACTOR_HELPER_SEND_AFTER,
    ACTOR_HELPER_TCP_WRITE,
    ACTOR_HELPER_TCP_CLOSE,
    ACTOR_HELPER_TCP_LISTEN,
    ACTOR_HELPER_TCP_LOCAL_PORT,
    ACTOR_HELPER_PUTS,
    ACTOR_HELPER_TO_STR,
    ACTOR_HELPER_STR_CONTAINS,
    ACTOR_HELPER_LEN,
    ACTOR_HELPER_PUSH,
    ACTOR_HELPER_INDEX_GET,
    ACTOR_HELPER_INDEX_SET,
    ACTOR_HELPER_INT_DIV,
    ACTOR_HELPER_INT_MOD,
    ACTOR_HELPER_NIF_CALL_SYNC,
    ACTOR_HELPER_NIF_CALL_ASYNC,
    ACTOR_HELPER_REGISTER,
    ACTOR_HELPER_WHEREIS,
    ACTOR_HELPER_SPAWN_SUPERVISED,
    ACTOR_HELPER_TCP_CONNECT,
    ACTOR_HELPER_FLOAT_FROM_BITS,
    ACTOR_HELPER_RUBY_ADD,
    ACTOR_HELPER_RUBY_SUB,
    ACTOR_HELPER_RUBY_MUL,
    ACTOR_HELPER_RUBY_DIV,
    ACTOR_HELPER_RUBY_LT,
    ACTOR_HELPER_POP_ARG,
    ACTOR_HELPER_OBJ_CLASS,
    ACTOR_HELPER_RAISE,
    ACTOR_HELPER_RESCUE_ENTER,
    ACTOR_HELPER_RESCUE_EXIT,
    ACTOR_HELPER_TAKE_EXC,
    ACTOR_HELPER_HAS_EXC,
    ACTOR_HELPER_STR_SPLIT,
    ACTOR_HELPER_STR_STRIP,
    ACTOR_HELPER_ARR_JOIN,
    ACTOR_HELPER_STR_STARTS_WITH,
    ACTOR_HELPER_STR_ENDS_WITH,
    ACTOR_HELPER_STR_REPLACE,
    ACTOR_HELPER_TO_I,
    ACTOR_HELPER_TO_F,
    ACTOR_HELPER_MAP_KEYS,
    ACTOR_HELPER_MAP_VALUES,
    ACTOR_HELPER_MAP_DELETE,
    ACTOR_HELPER_EMPTY,
    ACTOR_HELPER_HAS_KEY,
    ACTOR_HELPER_LINK,
    ACTOR_HELPER_TRAP_EXIT,
    ACTOR_HELPER_PORT_CALL,
    ACTOR_HELPER_PORT_CALL_ASYNC,
    ACTOR_HELPER_TLS_LISTEN,
    ACTOR_HELPER_CLOSURE_NEW,
    ACTOR_HELPER_CLOSURE_ENV_GET,
    ACTOR_HELPER_CLOSURE_CALL,
    ACTOR_HELPER_BLOCK_PUSH,
    ACTOR_HELPER_BLOCK_POP,
    ACTOR_HELPER_BLOCK_CURRENT,
    ACTOR_HELPER_RECV_TRY,
    ACTOR_HELPER_CORO_SUSPEND,
    ACTOR_HELPER_CORO_TAKE_FRAME,
    ACTOR_HELPER_MONITOR,
    ACTOR_HELPER_NODE_CONNECT,
    ACTOR_HELPER_WHEREIS_REMOTE,
    ACTOR_HELPER_NODE_SELF,
    ACTOR_HELPER_NODES,
    ACTOR_HELPER_OBJ_NEW_SIZED,
    ACTOR_HELPER_OBJ_GET_SLOT,
    ACTOR_HELPER_OBJ_SET_SLOT,
    ACTOR_HELPER_RUBY_CLASS,
    ACTOR_HELPER_IS_A,
    ACTOR_HELPER_RANGE_NEW,
    ACTOR_HELPER_RANGE_NEW_EXCL,
    ACTOR_HELPER_RANGE_TO_A,
    ACTOR_HELPER_INCLUDE,
    ACTOR_HELPER_RANGE_BOUNDS,
    ACTOR_HELPER_REGEX_NEW,
    ACTOR_HELPER_REGEX_MATCH_INDEX,
    ACTOR_HELPER_REGEX_MATCH,
    ACTOR_HELPER_REGEX_MATCH_BOOL,
    ACTOR_HELPER_REGEX_SCAN,
    ACTOR_HELPER_REGEX_SUB,
    ACTOR_HELPER_REGEX_GSUB,
    ACTOR_HELPER_REGEX_SOURCE,
    ACTOR_HELPER_ARG_COUNT,
    ACTOR_HELPER_PUSH_ARGS_ARRAY,
    ACTOR_HELPER_MAP_MERGE,
    ACTOR_HELPER_ARR_EXTEND,
    ACTOR_HELPER_ARR_SLICE,
    ACTOR_HELPER_HTTP_PARSE_STREAM,
    ACTOR_HELPER_HTTP_PARSE_REQUEST,
    ACTOR_HELPER_MAP_NEW_DEFAULT,
    ACTOR_HELPER_MAP_CLEAR,
    ACTOR_HELPER_REGEX_QUOTE,
    ACTOR_HELPER_STR_LJUST,
    ACTOR_HELPER_OBJ_IVAR_DEFINED,
    ACTOR_HELPER_BIT_SHL,
    ACTOR_HELPER_BIT_SHR,
    ACTOR_HELPER_MAP_ENTRY_KEY,
    ACTOR_HELPER_MAP_ENTRY_VAL,
    ACTOR_HELPER_DYNAMIC_SEND,
    ACTOR_HELPER_DYNAMIC_RESPOND_TO,
    ACTOR_HELPER_FRAME_PUSH,
    ACTOR_HELPER_FRAME_POP,
    ACTOR_HELPER_SET_LINE,
};

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::diagnostics::BacktraceFrame;
use crate::dist::{DistRuntime, NodeConfig};
use crate::engine::{CodeKvEngine, PaintOutcome};
use crate::hash::{SlotId, SlotKey};
use crate::io_reactor::{IoMetrics, IoReactor, SocketId};
use crate::ir::IrFunction;
use crate::nif::{NifFn, NifKind, NifRegistry};
use crate::port::{PortMetrics, PortPoolConfig, PortRegistry};
use crate::slab::{CoatQuality, SlabManifest};
use crate::value::{ActorHeap, DetachedValue, RedValue, DEFAULT_MAX_ACTOR_OBJECTS};

const DIRTY_IO_WORKERS: usize = 2;

pub(super) const MAX_PREEMPT_YIELD_DEPTH: u8 = 4;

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
pub(super) struct MonitorEntry {
    pub(super) watcher: ActorId,
    pub(super) structured: bool,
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
pub(super) enum ReceiveFilter {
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
    pub(super) fn from_heap_val(heap: &ActorHeap, raw: i64) -> Result<Self, ()> {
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

    pub(super) fn matches(&self, payload: &DetachedValue) -> bool {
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

pub(super) struct CoroWait {
    pub(super) frame: RedValue,
    pub(super) filter: ReceiveFilter,
    pub(super) wait_seq: u64,
    pub(super) has_timeout_token: bool,
}

pub(super) struct SuspendRequest {
    pub(super) frame: RedValue,
    pub(super) filter: ReceiveFilter,
    pub(super) timeout_ms: Option<u64>,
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

pub(super) const DEFAULT_MAX_MAILBOX_SIZE: usize = 10_000;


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

pub(super) struct ActorCold {
    pub(super) monitors: Vec<MonitorEntry>,
    pub(super) links: HashSet<ActorId>,
    pub(super) supervisor: Option<SupervisorPolicy>,
    pub(super) sup_group: Option<SupervisorGroupId>,
    pub(super) coro_wait: Option<CoroWait>,
    pub(super) pending_resume: Option<(RedValue, ActorMessage)>,
    pub(super) last_crash: Option<ActorCrashInfo>,
}

impl ActorCold {
    pub(super) fn new() -> Self {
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

pub(super) struct Actor {
    pub(super) slot_id: SlotId,
    pub(super) state: i64,
    pub(super) heap: ActorHeap,
    pub(super) gc_threshold: usize,
    pub(super) mailbox: VecDeque<ActorMessage>,
    pub(super) max_mailbox_size: usize,
    pub(super) status: ActorStatus,
    pub(super) killed: Arc<AtomicBool>,
    pub(super) max_total_reductions: Option<u64>,
    pub(super) used_reductions: u64,
    pub(super) trap_exit: bool,
    pub(super) wait_seq: u64,
    pub(super) cold: Option<Box<ActorCold>>,
}

impl Actor {
    #[inline]
    pub(super) fn cold_mut(&mut self) -> &mut ActorCold {
        self.cold.get_or_insert_with(|| Box::new(ActorCold::new()))
    }

    #[inline]
    pub(super) fn take_monitors_and_links(&mut self) -> (Vec<MonitorEntry>, HashSet<ActorId>) {
        if let Some(c) = self.cold.as_mut() {
            (std::mem::take(&mut c.monitors), std::mem::take(&mut c.links))
        } else {
            (Vec::new(), HashSet::new())
        }
    }

    #[inline]
    pub(super) fn clear_coro_state(&mut self) -> bool {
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

pub(super) struct ActorTable {
    shards: [Mutex<HashMap<ActorId, Arc<Mutex<Actor>>>>; ACTOR_TABLE_SHARDS],
    live_count: AtomicUsize,
}

impl ActorTable {
    pub(super) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(HashMap::new())),
            live_count: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn shard_idx(pid: ActorId) -> usize {
        (pid.0 as usize) & (ACTOR_TABLE_SHARDS - 1)
    }

    pub(super) fn insert(&self, pid: ActorId, actor: Arc<Mutex<Actor>>) {
        let prev = self.shards[Self::shard_idx(pid)]
            .lock()
            .unwrap()
            .insert(pid, actor);
        if prev.is_none() {
            self.live_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn get(&self, pid: ActorId) -> Option<Arc<Mutex<Actor>>> {
        self.shards[Self::shard_idx(pid)]
            .lock()
            .unwrap()
            .get(&pid)
            .cloned()
    }

    pub(super) fn remove(&self, pid: ActorId) -> Option<Arc<Mutex<Actor>>> {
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
    pub(super) fn len(&self) -> usize {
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

const MAX_DEAD_RECORDS: usize = 4096;

struct DeadActorRingInner {
    order: VecDeque<(ActorId, ExitReason, Option<ActorCrashInfo>)>,
    index: HashMap<ActorId, (ExitReason, Option<ActorCrashInfo>)>,
}

pub(super) struct DeadActorRing {
    inner: Mutex<DeadActorRingInner>,
}

impl DeadActorRing {
    pub(super) fn new() -> Self {
        Self {
            inner: Mutex::new(DeadActorRingInner {
                order: VecDeque::new(),
                index: HashMap::new(),
            }),
        }
    }

    pub(super) fn record(&self, pid: ActorId, reason: ExitReason, crash_info: Option<ActorCrashInfo>) {
        let mut g = self.inner.lock().unwrap();
        g.index.insert(pid, (reason, crash_info.clone()));
        g.order.push_back((pid, reason, crash_info));
        while g.order.len() > MAX_DEAD_RECORDS {
            if let Some((old_pid, _, _)) = g.order.pop_front() {
                g.index.remove(&old_pid);
            }
        }
    }

    pub(super) fn get(&self, pid: ActorId) -> Option<ExitReason> {
        self.inner.lock().unwrap().index.get(&pid).map(|(r, _)| *r)
    }

    pub(super) fn get_crash(&self, pid: ActorId) -> Option<ActorCrashInfo> {
        self.inner
            .lock()
            .unwrap()
            .index
            .get(&pid)
            .and_then(|(_, info)| info.clone())
    }

    pub(super) fn contains(&self, pid: ActorId) -> bool {
        self.inner.lock().unwrap().index.contains_key(&pid)
    }
}

thread_local! {
    pub(super) static WORKER_IDX: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub(super) struct RunQueues {
    local: Vec<Mutex<VecDeque<ActorId>>>,
    worker_count: usize,
    park_mu: Mutex<()>,
    park_cv: Condvar,
    sleeping_workers: AtomicUsize,
}

impl RunQueues {
    pub(super) fn new(worker_count: usize) -> Self {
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
    pub(super) fn push(&self, pid: ActorId) {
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
    pub(super) fn try_pop(&self, my_idx: usize) -> Option<ActorId> {
        if let Some(pid) = self.local[my_idx].lock().unwrap().pop_front() {
            return Some(pid);
        }
        self.try_steal(my_idx)
    }

    pub(super) fn pop_or_park(&self, my_idx: usize, shutdown: &AtomicBool) -> Option<ActorId> {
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

    pub(super) fn notify_all(&self) {
        let _g = self.park_mu.lock().unwrap();
        self.park_cv.notify_all();
    }
}

pub(super) struct AtomicActorMetrics {
    pub(super) spawned: AtomicU64,
    pub(super) messages_sent: AtomicU64,
    pub(super) messages_processed: AtomicU64,
    pub(super) preemptions: AtomicU64,
    pub(super) crashes: AtomicU64,
    pub(super) supervisor_restarts: AtomicU64,
    pub(super) nif_sync_calls: AtomicU64,
    pub(super) nif_async_calls: AtomicU64,
    pub(super) mailbox_drops: AtomicU64,
    pub(super) gc_collections: AtomicU64,
    pub(super) gc_objects_reclaimed: AtomicU64,
}

impl AtomicActorMetrics {
    pub(super) fn new() -> Self {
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

    pub(super) fn snapshot(&self) -> ActorMetrics {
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
        for (idx, h) in helpers::actor_helpers().into_iter().enumerate() {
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
            dead_actors: DeadActorRing::new(),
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
