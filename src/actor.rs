use core::ffi::c_void;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::dispatch::{default_interpreter_trampoline, SlotFn, VmContext};
use crate::engine::{CodeKvEngine, PaintOutcome};
use crate::hash::{SlotId, SlotKey};
use crate::ir::IrFunction;
use crate::opt::inject_reductions;
use crate::runtime_lifter::RuntimeCatalog;
use crate::slab::CoatQuality;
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

pub const ACTOR_ABORT_SENTINEL: i64 = i64::MIN + 0x24;
const MAX_ACTOR_HEAP_WORDS: usize = 4096;
const MAX_PREEMPT_YIELD_DEPTH: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActorId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    Normal,
    Killed,
    ReductionLimit,
    Crashed(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActorStatus {
    Waiting,
    Runnable,
    Running,
    Dead(ExitReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActorMessage {
    pub from: ActorId,
    pub value: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SupervisorPolicy {
    pub restart_slot: SlotId,
    pub init_state: i64,
    pub max_restarts: u32,
    pub restarts: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActorMetrics {
    pub spawned: u64,
    pub messages_sent: u64,
    pub messages_processed: u64,
    pub preemptions: u64,
    pub crashes: u64,
    pub supervisor_restarts: u64,
}

struct Actor {
    slot_id: SlotId,
    state: i64,
    heap: Vec<i64>,
    mailbox: VecDeque<ActorMessage>,
    status: ActorStatus,
    killed: Arc<AtomicBool>,
    max_total_reductions: Option<u64>,
    used_reductions: u64,
    monitors: Vec<ActorId>,
    supervisor: Option<SupervisorPolicy>,
}

struct AtomicActorMetrics {
    spawned: AtomicU64,
    messages_sent: AtomicU64,
    messages_processed: AtomicU64,
    preemptions: AtomicU64,
    crashes: AtomicU64,
    supervisor_restarts: AtomicU64,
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
        }
    }
}

struct ActorExecCtx<'a> {
    system: &'a ActorSystemInner,
    pid: ActorId,
    heap: Vec<i64>,
    killed: Arc<AtomicBool>,
    max_total_reductions: Option<u64>,
    used_reductions: u64,
    crashed: Option<ExitReason>,
    yield_depth: u8,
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

unsafe extern "C" fn helper_self_pid(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    exec_ctx(ctx).pid.0 as i64
}

unsafe extern "C" fn helper_send(ctx: *mut VmContext, target_pid: i64, value: i64) -> i64 {
    let e = exec_ctx(ctx);
    if target_pid <= 0 {
        return 0;
    }
    if e.system.send(e.pid, ActorId(target_pid as u64), value) {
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
    let w = words as usize;
    let cur = e.heap.len();
    let Some(new_len) = cur.checked_add(w) else {
        return -1;
    };
    if new_len > MAX_ACTOR_HEAP_WORDS {
        return -1;
    }
    e.heap.resize(new_len, 0);
    cur as i64
}

unsafe extern "C" fn helper_heap_load(ctx: *mut VmContext, offset: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if offset < 0 || (offset as usize) >= e.heap.len() {
        e.crashed = Some(ExitReason::Crashed(-2));
        (*ctx).reductions = 0;
        return 0;
    }
    e.heap[offset as usize]
}

unsafe extern "C" fn helper_heap_store(ctx: *mut VmContext, offset: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    if offset < 0 || (offset as usize) >= e.heap.len() {
        e.crashed = Some(ExitReason::Crashed(-2));
        (*ctx).reductions = 0;
        return 0;
    }
    e.heap[offset as usize] = val;
    val
}

unsafe extern "C" fn helper_crash(ctx: *mut VmContext, reason: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.crashed = Some(ExitReason::Crashed(reason));
    (*ctx).reductions = 0;
    ACTOR_ABORT_SENTINEL
}

unsafe extern "C" fn helper_mri_to_zend(_ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let n = v >> 1;
    (((n as u64) << 4) | 4) as i64
}

unsafe extern "C" fn helper_zend_to_mri(_ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let n = v >> 4;
    (((n as u64) << 1) | 1) as i64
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
        let next_pid = {
            let mut q = sys.run_queue.lock().unwrap();
            q.pop_front()
        };
        if let Some(pid) = next_pid {
            sys.execute_one_turn(pid, e.yield_depth + 1);
        }
        thread::yield_now();
    }

    0
}

struct ActorSystemInner {
    engine: Mutex<CodeKvEngine>,
    dispatch_base: usize,
    rt_helpers: usize,
    max_slots: usize,
    reductions_per_slice: u64,
    next_pid: AtomicU64,
    actors: Mutex<HashMap<ActorId, Arc<Mutex<Actor>>>>,
    run_queue: Mutex<VecDeque<ActorId>>,
    run_cv: Condvar,
    pending_turns: AtomicUsize,
    idle_lock: Mutex<()>,
    idle_cv: Condvar,
    shutdown: AtomicBool,
    metrics: AtomicActorMetrics,
}

/// BEAM-style share-nothing preemptive actor runtime backed by `CodeKvEngine`.
pub struct ActorSystem {
    inner: Arc<ActorSystemInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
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
        let helpers: [SlotFn; 9] = [
            helper_self_pid,
            helper_send,
            helper_spawn,
            helper_heap_alloc,
            helper_heap_load,
            helper_heap_store,
            helper_crash,
            helper_mri_to_zend,
            helper_zend_to_mri,
        ];
        for (idx, h) in helpers.into_iter().enumerate() {
            engine.register_helper(idx, h);
        }
        let dispatch_base = engine.dispatch_base_ptr() as usize;
        let rt_helpers = engine.rt_helpers_ptr() as usize;
        let worker_count = num_workers.clamp(1, 16);
        let slice = reductions_per_slice.max(1).min(i64::MAX as u64 / 4);

        let inner = Arc::new(ActorSystemInner {
            engine: Mutex::new(engine),
            dispatch_base,
            rt_helpers,
            max_slots,
            reductions_per_slice: slice,
            next_pid: AtomicU64::new(1),
            actors: Mutex::new(HashMap::new()),
            run_queue: Mutex::new(VecDeque::new()),
            run_cv: Condvar::new(),
            pending_turns: AtomicUsize::new(0),
            idle_lock: Mutex::new(()),
            idle_cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
            metrics: AtomicActorMetrics::new(),
        });

        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let inner_cloned = Arc::clone(&inner);
            handles.push(thread::spawn(move || inner_cloned.worker_loop()));
        }

        Ok(Arc::new(Self {
            inner,
            workers: Mutex::new(handles),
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

    pub fn paint_actor_ir(
        &self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        ir: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        self.inner.paint_actor_ir(slot_id, key, quality, ir)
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
        self.inner.monitor(watcher, target)
    }

    pub fn send(&self, from: ActorId, to: ActorId, value: i64) -> bool {
        self.inner.send(from, to, value)
    }

    pub fn kill(&self, pid: ActorId) -> bool {
        self.inner.kill(pid)
    }

    pub fn actor_state(&self, pid: ActorId) -> Option<i64> {
        self.inner.actor_state(pid)
    }

    pub fn actor_status(&self, pid: ActorId) -> Option<ActorStatus> {
        self.inner.actor_status(pid)
    }

    pub fn actor_reductions(&self, pid: ActorId) -> Option<u64> {
        self.inner.actor_reductions(pid)
    }

    pub fn metrics(&self) -> ActorMetrics {
        self.inner.metrics()
    }

    pub fn wait_idle(&self, timeout: Duration) -> bool {
        self.inner.wait_idle(timeout)
    }
}

impl Drop for ActorSystem {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, Ordering::Release);
        {
            let _q = self.inner.run_queue.lock().unwrap();
            self.inner.run_cv.notify_all();
        }
        let handles = std::mem::take(&mut *self.workers.lock().unwrap());
        for h in handles {
            let _ = h.join();
        }
    }
}

impl ActorSystemInner {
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

    fn spawn(&self, slot_id: SlotId, init_state: i64) -> ActorId {
        self.spawn_internal(slot_id, init_state, None, None)
    }

    fn spawn_with_budget(
        &self,
        slot_id: SlotId,
        init_state: i64,
        max_total_reductions: Option<u64>,
    ) -> ActorId {
        self.spawn_internal(slot_id, init_state, max_total_reductions, None)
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
        )
    }

    fn spawn_internal(
        &self,
        slot_id: SlotId,
        init_state: i64,
        max_total_reductions: Option<u64>,
        supervisor: Option<SupervisorPolicy>,
    ) -> ActorId {
        let pid = ActorId(self.next_pid.fetch_add(1, Ordering::Relaxed));
        let actor = Arc::new(Mutex::new(Actor {
            slot_id,
            state: init_state,
            heap: Vec::new(),
            mailbox: VecDeque::new(),
            status: ActorStatus::Waiting,
            killed: Arc::new(AtomicBool::new(false)),
            max_total_reductions,
            used_reductions: 0,
            monitors: Vec::new(),
            supervisor,
        }));
        self.actors.lock().unwrap().insert(pid, actor);
        self.metrics.spawned.fetch_add(1, Ordering::Relaxed);
        pid
    }

    pub fn monitor(&self, watcher: ActorId, target: ActorId) -> bool {
        let target_arc = self.actors.lock().unwrap().get(&target).cloned();
        let Some(arc) = target_arc else {
            let _ = self.send(target, watcher, Self::down_message(target));
            return false;
        };
        let mut guard = arc.lock().unwrap();
        if matches!(guard.status, ActorStatus::Dead(_)) {
            drop(guard);
            let _ = self.send(target, watcher, Self::down_message(target));
            return true;
        }
        guard.monitors.push(watcher);
        true
    }

    pub fn send(&self, from: ActorId, to: ActorId, value: i64) -> bool {
        let target_arc = self.actors.lock().unwrap().get(&to).cloned();
        let Some(arc) = target_arc else {
            return false;
        };

        let should_enqueue = {
            let mut actor = arc.lock().unwrap();
            if matches!(actor.status, ActorStatus::Dead(_)) || actor.killed.load(Ordering::Acquire)
            {
                return false;
            }
            actor.mailbox.push_back(ActorMessage { from, value });
            if actor.status == ActorStatus::Waiting {
                actor.status = ActorStatus::Runnable;
                true
            } else {
                false
            }
        };

        self.metrics.messages_sent.fetch_add(1, Ordering::Relaxed);
        if should_enqueue {
            self.enqueue_runnable(to);
        }
        true
    }

    pub fn kill(&self, pid: ActorId) -> bool {
        let target_arc = self.actors.lock().unwrap().get(&pid).cloned();
        let Some(arc) = target_arc else {
            return false;
        };

        let monitors_to_notify = {
            let mut actor = arc.lock().unwrap();
            if matches!(actor.status, ActorStatus::Dead(_)) {
                return false;
            }
            actor.killed.store(true, Ordering::Release);
            if actor.status == ActorStatus::Waiting {
                actor.status = ActorStatus::Dead(ExitReason::Killed);
                actor.heap = Vec::new();
                actor.mailbox.clear();
                std::mem::take(&mut actor.monitors)
            } else {
                return true;
            }
        };

        for watcher in monitors_to_notify {
            let _ = self.send(pid, watcher, Self::down_message(pid));
        }
        true
    }

    pub fn actor_state(&self, pid: ActorId) -> Option<i64> {
        let arc = self.actors.lock().unwrap().get(&pid).cloned()?;
        let val = arc.lock().unwrap().state;
        Some(val)
    }

    pub fn actor_status(&self, pid: ActorId) -> Option<ActorStatus> {
        let arc = self.actors.lock().unwrap().get(&pid).cloned()?;
        let st = arc.lock().unwrap().status;
        Some(st)
    }

    pub fn actor_reductions(&self, pid: ActorId) -> Option<u64> {
        let arc = self.actors.lock().unwrap().get(&pid).cloned()?;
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
        let mut q = self.run_queue.lock().unwrap();
        q.push_back(pid);
        self.run_cv.notify_one();
    }

    fn mark_turn_finished_no_requeue(&self) {
        if self.pending_turns.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _g = self.idle_lock.lock().unwrap();
            self.idle_cv.notify_all();
        }
    }

    fn worker_loop(&self) {
        loop {
            let next = {
                let mut q = self.run_queue.lock().unwrap();
                loop {
                    if let Some(pid) = q.pop_front() {
                        break Some(pid);
                    }
                    if self.shutdown.load(Ordering::Acquire) {
                        break None;
                    }
                    q = self.run_cv.wait(q).unwrap();
                }
            };

            let Some(pid) = next else {
                return;
            };
            self.execute_one_turn(pid, 0);
        }
    }

    fn execute_one_turn(&self, pid: ActorId, yield_depth: u8) {
        let actor_arc = { self.actors.lock().unwrap().get(&pid).cloned() };
        let Some(arc) = actor_arc else {
            self.mark_turn_finished_no_requeue();
            return;
        };

        enum Prep {
            Run {
                slot_id: SlotId,
                state: i64,
                msg: ActorMessage,
                heap: Vec<i64>,
                killed: Arc<AtomicBool>,
                max_total_reductions: Option<u64>,
                used_reductions: u64,
            },
            KilledInQueue(Vec<ActorId>),
            EmptyMailbox,
        }

        let prep = {
            let mut actor = arc.lock().unwrap();
            if actor.killed.load(Ordering::Acquire) {
                actor.status = ActorStatus::Dead(ExitReason::Killed);
                actor.heap = Vec::new();
                actor.mailbox.clear();
                Prep::KilledInQueue(std::mem::take(&mut actor.monitors))
            } else if let Some(msg) = actor.mailbox.pop_front() {
                actor.status = ActorStatus::Running;
                Prep::Run {
                    slot_id: actor.slot_id,
                    state: actor.state,
                    msg,
                    heap: std::mem::take(&mut actor.heap),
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
                for watcher in monitors {
                    let _ = self.send(pid, watcher, Self::down_message(pid));
                }
                self.mark_turn_finished_no_requeue();
            }
            Prep::Run {
                slot_id,
                state,
                msg,
                heap,
                killed,
                max_total_reductions,
                used_reductions,
            } => {
                let mut ectx = ActorExecCtx {
                    system: self,
                    pid,
                    heap,
                    killed: Arc::clone(&killed),
                    max_total_reductions,
                    used_reductions,
                    crashed: None,
                    yield_depth,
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
                let res = if (slot_id as usize) < self.max_slots {
                    unsafe {
                        let base = self.dispatch_base as *const AtomicUsize;
                        let addr = (*base.add(slot_id as usize)).load(Ordering::Acquire);
                        let fn_ptr = core::mem::transmute::<usize, SlotFn>(addr);
                        fn_ptr(&mut ctx as *mut VmContext, state, msg.value)
                    }
                } else {
                    ACTOR_ABORT_SENTINEL
                };

                let tail_spent = slice_budget.saturating_sub(ctx.reductions).max(0) as u64;
                let total_used = ectx.used_reductions.saturating_add(tail_spent);

                let fail_reason = if let Some(r) = ectx.crashed {
                    Some(r)
                } else if ectx.killed.load(Ordering::Acquire) {
                    Some(ExitReason::Killed)
                } else if res == ACTOR_ABORT_SENTINEL {
                    Some(ExitReason::Crashed(-1))
                } else {
                    None
                };

                self.metrics
                    .messages_processed
                    .fetch_add(1, Ordering::Relaxed);

                enum NextStep {
                    RequeueSameTurn,
                    Idle,
                    Dead(Vec<ActorId>),
                }

                let next_step = {
                    let mut actor = arc.lock().unwrap();
                    actor.used_reductions = total_used;

                    if let Some(reason) = fail_reason {
                        self.metrics.crashes.fetch_add(1, Ordering::Relaxed);
                        actor.heap = Vec::new();
                        let can_restart = reason != ExitReason::Killed
                            && actor
                                .supervisor
                                .as_ref()
                                .is_some_and(|s| s.restarts < s.max_restarts);
                        if can_restart {
                            let (restart_slot, init_state) = {
                                let sup = actor.supervisor.as_mut().unwrap();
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
                            NextStep::Dead(std::mem::take(&mut actor.monitors))
                        }
                    } else {
                        actor.state = res;
                        actor.heap = ectx.heap;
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
                        let mut q = self.run_queue.lock().unwrap();
                        q.push_back(pid);
                        self.run_cv.notify_one();
                    }
                    NextStep::Idle => {
                        self.mark_turn_finished_no_requeue();
                    }
                    NextStep::Dead(monitors) => {
                        for watcher in monitors {
                            let _ = self.send(pid, watcher, Self::down_message(pid));
                        }
                        self.mark_turn_finished_no_requeue();
                    }
                }
            }
        }
    }
}
