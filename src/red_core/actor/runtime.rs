use core::ffi::c_void;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::dispatch::{default_interpreter_trampoline, SlotFn, VmContext};
use crate::dist::DistRuntime;
use crate::engine::{CodeKvEngine, PaintOutcome};
use crate::hash::{SlotId, SlotKey};
use crate::io_reactor::{AcceptMode, IoMetrics, IoReactor, SocketId};
use crate::ir::IrFunction;
use crate::nif::{DirtyJob, DirtyJobKind, NifKind, NifRegistry};
use crate::opt::inject_reductions;
use crate::port::PortRegistry;
use crate::slab::{CoatQuality, SlabManifest};
use crate::value::{ActorHeap, DetachedValue, RedValue, RED_NIL};

use super::helpers::{
    actor_yield_trampoline, build_backtrace, nif_error_map, ActorExecCtx, ACTOR_ABORT_SENTINEL,
};
use super::{
    Actor, ActorCold, ActorCrashInfo, ActorId, ActorMessage, ActorMetrics, ActorStatus, ActorTable,
    AtomicActorMetrics, CoroWait, DeadActorRing, DispatchTarget, ExitReason, MonitorEntry,
    RestartStrategy, RunQueues, SlotDebugInfo, SupervisorGroupId, SupervisorPolicy,
    DEFAULT_MAX_MAILBOX_SIZE, WORKER_IDX,
};

pub(super) struct SupervisorGroup {
    strategy: RestartStrategy,
    children: Vec<(ActorId, SlotId, i64)>,
    max_restarts: u32,
    restarts: u32,
}


pub(crate) struct ActorSystemInner {
    pub(super) engine: Mutex<CodeKvEngine>,
    pub(super) dispatch_base: usize,
    pub(super) rt_helpers: usize,
    pub(super) max_slots: usize,
    pub(super) reductions_per_slice: u64,
    pub(super) next_pid: AtomicU64,
    pub(super) actors: ActorTable,
    pub(super) dead_actors: DeadActorRing,
    pub(super) run_queues: RunQueues,
    pub(super) pending_turns: AtomicUsize,
    pub(super) idle_lock: Mutex<()>,
    pub(super) idle_cv: Condvar,
    pub(super) shutdown: AtomicBool,
    pub(super) metrics: AtomicActorMetrics,
    pub(super) reactor: Arc<IoReactor>,
    pub(super) nifs: NifRegistry,
    pub(super) ports: PortRegistry,
    pub(super) dirty_queue: Mutex<VecDeque<DirtyJob>>,
    pub(super) dirty_cv: Condvar,
    pub(super) registry: Mutex<HashMap<u32, ActorId>>,
    pub(super) next_sup_group: AtomicU64,
    pub(super) sup_groups: Mutex<HashMap<SupervisorGroupId, SupervisorGroup>>,
    pub(super) capture_output: AtomicBool,
    pub(super) captured_output: Mutex<Vec<String>>,
    pub(super) dist: Arc<DistRuntime>,
    pub(super) max_heap_objects: AtomicUsize,
    pub(super) dispatch_table: Mutex<Arc<HashMap<(u32, u32), DispatchTarget>>>,
    pub(super) slot_debug: Mutex<Arc<HashMap<SlotId, SlotDebugInfo>>>,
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
        if !self.is_actor_alive(owner_pid) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "owner actor is dead",
            ));
        }
        self.reactor.tcp_connect(addr, owner_pid)
    }

    pub(crate) fn is_actor_alive(&self, pid: ActorId) -> bool {
        let Some(arc) = self.actors.get(pid) else {
            return false;
        };
        let actor = arc.lock().unwrap();
        !matches!(actor.status, ActorStatus::Dead(_)) && !actor.killed.load(Ordering::Acquire)
    }

    pub(super) fn finalize_dead_actor(
        &self,
        pid: ActorId,
        reason: ExitReason,
        crash_info: Option<ActorCrashInfo>,
    ) {
        self.dead_actors.record(pid, reason, crash_info);
        self.actors.remove(pid);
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

    pub(super) fn unregister_pid(&self, pid: ActorId) {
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
    pub(super) fn down_message(pid: ActorId) -> i64 {
        -(pid.0 as i64)
    }

    pub(super) fn quality(&self, slot_id: SlotId) -> CoatQuality {
        self.engine.lock().unwrap().quality(slot_id)
    }

    pub(super) fn matches_active_key(&self, slot_id: SlotId, expected: SlotKey) -> bool {
        self.engine
            .lock()
            .unwrap()
            .active_key(slot_id)
            .is_some_and(|k| k == expected)
    }

    pub(super) fn manifest(&self) -> Option<SlabManifest> {
        self.engine.lock().unwrap().manifest().cloned()
    }

    pub(super) fn set_manifest(&self, manifest: &SlabManifest) -> io::Result<()> {
        self.engine.lock().unwrap().set_manifest(manifest)
    }

    pub(super) fn invalidate_slot(&self, slot_id: SlotId) -> io::Result<Vec<SlotId>> {
        self.engine.lock().unwrap().invalidate(slot_id)
    }

    pub(super) fn transitive_rev_deps(&self, slot_id: SlotId) -> Vec<SlotId> {
        self.engine.lock().unwrap().transitive_rev_deps(slot_id)
    }

    pub(super) fn paint_actor_ir(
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

    pub(super) fn repaint_actor_ir(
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

    pub(crate) fn spawn(&self, slot_id: SlotId, init_state: i64) -> ActorId {
        self.spawn_internal(slot_id, init_state, None, None, None)
    }

    pub(super) fn spawn_with_budget(
        &self,
        slot_id: SlotId,
        init_state: i64,
        max_total_reductions: Option<u64>,
    ) -> ActorId {
        self.spawn_internal(slot_id, init_state, max_total_reductions, None, None)
    }

    pub(super) fn spawn_supervised(&self, slot_id: SlotId, init_state: i64, max_restarts: u32) -> ActorId {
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

    pub(super) fn spawn_internal(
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

    pub(super) fn monitor_internal(&self, watcher: ActorId, target: ActorId, structured: bool) -> bool {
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
            let (reason, found) = match self.dead_actors.get(target) {
                Some(r) => (r, true),
                None => (ExitReason::Crashed(-1), false),
            };
            if structured {
                let _ = self.send_detached(
                    target,
                    watcher,
                    Self::structured_down_message(target, reason),
                );
            } else {
                let _ = self.send(target, watcher, Self::down_message(target));
            }
            return found;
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

    pub(super) fn notify_monitors(&self, dead_pid: ActorId, reason: ExitReason, monitors: Vec<MonitorEntry>) {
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
            let reason = self
                .dead_actors
                .get(target)
                .unwrap_or(ExitReason::Crashed(-1));
            let _ = self.dist.send_down_notify(
                watcher,
                target,
                Self::exit_reason_code(reason),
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
            let reason = self.dead_actors.get(b).unwrap_or(ExitReason::Crashed(-1));
            let _ = self
                .dist
                .send_exit_signal(b, remote_a, Self::exit_reason_code(reason));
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

    pub(super) fn notify_links(&self, dead_pid: ActorId, reason: ExitReason, links: HashSet<ActorId>) {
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
                let ra = self.dead_actors.get(a).unwrap_or(ExitReason::Crashed(-1));
                let _ = self
                    .dist
                    .send_exit_signal(a, b, Self::exit_reason_code(ra));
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
                let rb = self.dead_actors.get(b).unwrap_or(ExitReason::Crashed(-1));
                self.deliver_exit_signal(b, rb, a);
                return false;
            }
            (None, Some(_)) => {
                let ra = self.dead_actors.get(a).unwrap_or(ExitReason::Crashed(-1));
                self.deliver_exit_signal(a, ra, b);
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
                drop(actor);
                self.reactor.close_for_owner(pid);
                self.unregister_pid(pid);
                return true;
            }
        };

        self.finalize_dead_actor(pid, ExitReason::Killed, None);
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
        if let Some(arc) = self.actors.get(pid) {
            let cnt = arc.lock().unwrap().heap.object_count();
            return Some(cnt);
        }
        if self.dead_actors.contains(pid) {
            Some(0)
        } else {
            None
        }
    }

    pub fn actor_status(&self, pid: ActorId) -> Option<ActorStatus> {
        if let Some(arc) = self.actors.get(pid) {
            let st = arc.lock().unwrap().status;
            return Some(st);
        }
        self.dead_actors.get(pid).map(ActorStatus::Dead)
    }

    pub fn actor_last_crash(&self, pid: ActorId) -> Option<ActorCrashInfo> {
        if let Some(arc) = self.actors.get(pid) {
            let actor = arc.lock().unwrap();
            return actor.cold.as_ref().and_then(|c| c.last_crash.clone());
        }
        self.dead_actors.get_crash(pid)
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

    pub(super) fn mark_turn_finished_no_requeue(&self) {
        if self.pending_turns.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _g = self.idle_lock.lock().unwrap();
            self.idle_cv.notify_all();
        }
    }

    pub(super) fn worker_loop(&self, worker_idx: usize) {
        WORKER_IDX.with(|c| c.set(Some(worker_idx)));
        loop {
            let Some(pid) = self.run_queues.pop_or_park(worker_idx, &self.shutdown) else {
                return;
            };
            self.execute_one_turn(pid, 0);
        }
    }

    pub(super) fn dirty_worker_loop(&self) {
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

    pub(super) fn execute_one_turn(&self, pid: ActorId, yield_depth: u8) {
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
            KilledInQueue {
                monitors: Vec<MonitorEntry>,
                links: HashSet<ActorId>,
                release_token: bool,
            },
            EmptyMailbox,
        }

        let prep = {
            let mut actor = arc.lock().unwrap();
            if actor.killed.load(Ordering::Acquire) {
                actor.status = ActorStatus::Dead(ExitReason::Killed);
                actor.heap.clear();
                actor.mailbox.clear();
                let release_token = actor.clear_coro_state();
                let (monitors, links) = actor.take_monitors_and_links();
                Prep::KilledInQueue {
                    monitors,
                    links,
                    release_token,
                }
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
            Prep::KilledInQueue {
                monitors,
                links,
                release_token,
            } => {
                self.finalize_dead_actor(pid, ExitReason::Killed, None);
                self.reactor.close_for_owner(pid);
                self.unregister_pid(pid);
                self.notify_monitors(pid, ExitReason::Killed, monitors);
                self.notify_links(pid, ExitReason::Killed, links);
                if release_token {
                    self.mark_turn_finished_no_requeue();
                }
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
                        if obj_cnt >= gc_threshold || ectx.heap.needs_compaction() {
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
                        } else if obj_cnt >= gc_threshold || ectx.heap.needs_compaction() {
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
                    Dead(
                        ExitReason,
                        Vec<MonitorEntry>,
                        HashSet<ActorId>,
                        Option<ActorCrashInfo>,
                    ),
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
                                let crash_info = if let ExitReason::Crashed(code) = reason {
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
                                    actor.cold_mut().last_crash = Some(info.clone());
                                    Some(info)
                                } else {
                                    None
                                };
                                let (monitors, links) = actor.take_monitors_and_links();
                                NextStep::Dead(reason, monitors, links, crash_info)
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
                            NextStep::Dead(ExitReason::Killed, monitors, links, None)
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
                    NextStep::Dead(reason, monitors, links, crash_info) => {
                        self.finalize_dead_actor(pid, reason, crash_info);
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

    pub(super) fn handle_group_crash(&self, gid: SupervisorGroupId, crashed_pid: ActorId, reason: ExitReason) {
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
                let mut should_finalize = false;
                let (monitors, links) = if let Some(arc) = child_arc {
                    let mut actor = arc.lock().unwrap();
                    if child_pid == crashed_pid || !matches!(actor.status, ActorStatus::Dead(_)) {
                        release_token = actor.clear_coro_state();
                        actor.status = ActorStatus::Dead(reason);
                        actor.heap.clear();
                        actor.mailbox.clear();
                        should_finalize = true;
                        actor.take_monitors_and_links()
                    } else {
                        (Vec::new(), HashSet::new())
                    }
                } else {
                    (Vec::new(), HashSet::new())
                };
                if should_finalize {
                    self.finalize_dead_actor(child_pid, reason, None);
                }
                if release_token {
                    self.mark_turn_finished_no_requeue();
                }
                self.notify_monitors(child_pid, reason, monitors);
                self.notify_links(child_pid, reason, links);
            }
        }
    }
}
