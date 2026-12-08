use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use red_compiler::yarv::{fix2int, int2fix};
use red_compiler::{
    zend_as_long, zend_long, ActorId, ActorStatus, ActorSystem, CoatQuality, IrBuilder,
    PaintOutcome, SlotKey, ACTOR_HELPER_CRASH, ACTOR_HELPER_HEAP_ALLOC, ACTOR_HELPER_HEAP_LOAD,
    ACTOR_HELPER_HEAP_STORE, ACTOR_HELPER_MRI_TO_ZEND, ACTOR_HELPER_SEND, ACTOR_HELPER_ZEND_TO_MRI,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_actor_{}_{}_{}.red.dust",
            name,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&p);
        Self(p)
    }
}

impl Drop for TempSlab {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn actor_preemptive_reduction_interleaving_on_single_worker() {
    let tmp = TempSlab::new("preempt_1w");
    let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 1, 150).expect("open");

    // Heavy loop actor (slot 1): loops `msg` times adding 1 to state.
    let loop_yarv = "\
HEADER 4 2
GETLOCAL 6
SETLOCAL 4
PUTFIX 0
SETLOCAL 3
JUMP 20
LABEL 10
GETLOCAL 4
PUTFIX 1
OPT_PLUS
SETLOCAL 4
GETLOCAL 3
PUTFIX 1
OPT_PLUS
SETLOCAL 3
LABEL 20
GETLOCAL 3
GETLOCAL 5
OPT_LT
BRANCHIF 10
GETLOCAL 4
LEAVE
";
    sys.paint_yarv_actor(1, "ruby:4.0:Actor#heavy", loop_yarv, 1, CoatQuality::Sealed)
        .expect("paint heavy");

    // Light ping actor (slot 2): returns state + msg.
    let add_yarv = "\
HEADER 2 2
GETLOCAL 4
GETLOCAL 3
OPT_PLUS
LEAVE
";
    sys.paint_yarv_actor(2, "ruby:4.0:Actor#ping", add_yarv, 1, CoatQuality::Sealed)
        .expect("paint ping");

    let heavy = sys.spawn(1, int2fix(0));
    let ping = sys.spawn(2, int2fix(10));

    // Send heavy job first (50_000 iterations on 1 worker), then ping while running/queued.
    assert!(sys.send(ActorId(0), heavy, int2fix(50_000)));
    assert!(sys.send(ActorId(0), ping, int2fix(32)));

    assert!(sys.wait_idle(Duration::from_secs(5)), "timed out waiting");
    assert_eq!(sys.actor_state(heavy).map(fix2int), Some(50_000));
    assert_eq!(sys.actor_state(ping).map(fix2int), Some(42));
    assert!(
        sys.metrics().preemptions >= 200,
        "expected hardware preemptions >= 200, got {:?}",
        sys.metrics()
    );
}

#[test]
fn actor_kill_aborts_compiled_infinite_loop() {
    let tmp = TempSlab::new("kill_inf");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 100).expect("open");

    // Infinite native loop: l0: jump l0 (with dummy unreachable ret for IrBuilder cleanliness).
    let mut b = IrBuilder::new();
    let p = b.param(0);
    let lbl = b.new_label();
    b.bind_label(lbl);
    b.jump(lbl);
    let unreachable_lbl = b.new_label();
    b.bind_label(unreachable_lbl);
    b.ret(p);
    let ir = b.build().expect("build inf loop");

    let key = SlotKey::from_parts("actor:inf", b"inf", 1);
    sys.paint_actor_ir(1, key, CoatQuality::Sealed, &ir)
        .expect("paint inf");

    let pid = sys.spawn(1, 0);
    assert!(sys.send(ActorId(0), pid, 1));

    // Wait briefly so worker definitely enters the infinite loop, then kill.
    std::thread::sleep(Duration::from_millis(10));
    let t0 = Instant::now();
    assert!(sys.kill(pid));
    assert!(
        sys.wait_idle(Duration::from_secs(2)),
        "infinite loop did not abort"
    );
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert!(matches!(
        sys.actor_status(pid),
        Some(ActorStatus::Dead(red_compiler::ExitReason::Killed))
    ));
}

#[test]
fn actor_otp_supervision_restart_and_monitor_down() {
    let tmp = TempSlab::new("supervisor");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 500).expect("open");

    // Slot 1 (supervised worker):
    // If msg < 0 => call ACTOR_HELPER_CRASH(-99)
    // Else return state + msg
    let mut b = IrBuilder::new();
    let state = b.param(0);
    let msg = b.param(1);
    let zero = b.const_i64(0);
    let l_crash = b.new_label();
    let l_ok = b.new_label();
    b.branch_lt(msg, zero, l_crash, l_ok);
    b.bind_label(l_crash);
    let code = b.const_i64(-99);
    let dead_val = b.call_helper(ACTOR_HELPER_CRASH, code, zero);
    b.ret(dead_val);
    b.bind_label(l_ok);
    let sum = b.add(state, msg);
    b.ret(sum);
    let ir = b.build().expect("build worker");
    let k1 = SlotKey::from_parts("actor:worker", b"sup", 1);
    sys.paint_actor_ir(1, k1, CoatQuality::Sealed, &ir)
        .expect("paint worker");

    // Slot 2 (monitor watcher): records last received msg as state.
    let mut b2 = IrBuilder::new();
    let _s2 = b2.param(0);
    let m2 = b2.param(1);
    b2.ret(m2);
    let ir2 = b2.build().expect("build watcher");
    let k2 = SlotKey::from_parts("actor:watcher", b"watch", 1);
    sys.paint_actor_ir(2, k2, CoatQuality::Sealed, &ir2)
        .expect("paint watcher");

    let watcher = sys.spawn(2, 0);
    // Allow 1 supervisor restart cleanly; 2nd crash must kill actor and notify watcher!
    let worker = sys.spawn_supervised(1, 100, 1);
    assert!(sys.monitor(watcher, worker));

    assert!(sys.send(ActorId(0), worker, 10)); // 100 + 10 = 110
    assert!(sys.send(ActorId(0), worker, -1)); // crash #1 -> supervised restart to init_state 100
    assert!(sys.send(ActorId(0), worker, 5)); // 100 + 5 = 105
    assert!(sys.wait_idle(Duration::from_secs(2)));

    assert_eq!(sys.actor_state(worker), Some(105));
    assert_eq!(sys.metrics().supervisor_restarts, 1);
    assert_eq!(sys.actor_state(watcher), Some(0)); // not dead yet

    // Crash #2 exceeds max_restarts (1) -> Dead(Crashed(-99)) & DOWN delivered to watcher.
    assert!(sys.send(ActorId(0), worker, -1));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert!(matches!(
        sys.actor_status(worker),
        Some(ActorStatus::Dead(red_compiler::ExitReason::Crashed(-99)))
    ));
    assert_eq!(
        sys.actor_state(watcher),
        Some(ActorSystem::down_message(worker))
    );
}

#[test]
fn actor_isolated_per_actor_heaps_on_four_threads() {
    let tmp = TempSlab::new("heaps");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 4, 500).expect("open");

    // Slot 1: on first call (state == 0), allocate 4 words, store msg*10 at idx 2, return 1.
    // On second call (state == 1), load idx 2 + msg and return result.
    let mut b = IrBuilder::new();
    let state = b.param(0);
    let msg = b.param(1);
    let zero = b.const_i64(0);
    let l_init = b.new_label();
    let l_read = b.new_label();
    b.branch_eq(state, zero, l_init, l_read);

    b.bind_label(l_init);
    let words = b.const_i64(4);
    let base = b.call_helper(ACTOR_HELPER_HEAP_ALLOC, words, zero);
    let two = b.const_i64(2);
    let idx = b.add(base, two);
    let ten = b.const_i64(10);
    let scaled = b.mul(msg, ten);
    let _ = b.call_helper(ACTOR_HELPER_HEAP_STORE, idx, scaled);
    let one = b.const_i64(1);
    b.ret(one);

    b.bind_label(l_read);
    let idx2 = b.const_i64(2);
    let loaded = b.call_helper(ACTOR_HELPER_HEAP_LOAD, idx2, zero);
    let out = b.add(loaded, msg);
    b.ret(out);

    let ir = b.build().expect("build heap actor");
    let key = SlotKey::from_parts("actor:heap", b"heap", 1);
    sys.paint_actor_ir(1, key, CoatQuality::Sealed, &ir)
        .expect("paint");

    let actors: Vec<ActorId> = (0..100).map(|_| sys.spawn(1, 0)).collect();
    for (i, &pid) in actors.iter().enumerate() {
        assert!(sys.send(ActorId(0), pid, (i as i64) + 1));
        assert!(sys.send(ActorId(0), pid, 7));
    }
    assert!(sys.wait_idle(Duration::from_secs(2)));

    for (i, &pid) in actors.iter().enumerate() {
        assert_eq!(sys.actor_state(pid), Some(((i as i64) + 1) * 10 + 7));
    }
}

#[test]
fn actor_ten_thousand_actors_and_warm_red_dust_restart() {
    let tmp = TempSlab::new("10k_warm");
    let add_yarv = "\
HEADER 2 2
GETLOCAL 4
GETLOCAL 3
OPT_PLUS
LEAVE
";
    let key = SlotKey::from_parts("ruby:4.0:Actor#acc", add_yarv.as_bytes(), 1);

    // Phase 1: Cold compile + 10,000 actors + 50,000 messages across 4 OS threads.
    let pids_expected: Vec<(ActorId, i64)> = {
        let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 4, 2000).expect("open cold");
        assert!(matches!(
            sys.paint_yarv_actor(1, "ruby:4.0:Actor#acc", add_yarv, 1, CoatQuality::Sealed)
                .expect("paint cold"),
            PaintOutcome::Painted(CoatQuality::Sealed)
        ));

        let mut pids = Vec::with_capacity(10_000);
        for i in 0..10_000i64 {
            let pid = sys.spawn(1, int2fix(i));
            pids.push((pid, i));
        }
        for round in 1..=5i64 {
            for &(pid, _) in &pids {
                assert!(sys.send(ActorId(0), pid, int2fix(round)));
            }
        }
        assert!(sys.wait_idle(Duration::from_secs(10)), "10k timeout");
        for &(pid, base) in &pids {
            assert_eq!(sys.actor_state(pid).map(fix2int), Some(base + 15));
        }
        assert_eq!(sys.metrics().messages_processed, 50_000);
        pids
    };

    // Phase 2: Fresh ActorSystem boots directly warm from red.dust with ZERO recompilation.
    let sys2 = ActorSystem::open(&tmp.0, 32, 256 * 1024, 4, 2000).expect("open warm");
    assert!(sys2.matches_active_key(1, key));
    assert_eq!(sys2.quality(1), CoatQuality::Sealed);

    let w_pid = sys2.spawn(1, int2fix(100));
    assert!(sys2.send(ActorId(0), w_pid, int2fix(23)));
    assert!(sys2.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys2.actor_state(w_pid).map(fix2int), Some(123));
    assert_eq!(pids_expected.len(), 10_000);
}

#[test]
fn actor_polyglot_ruby_mri_to_php_zend_to_ruby_collector_on_same_scheduler() {
    let tmp = TempSlab::new("polyglot");
    let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 2, 1000).expect("open");

    // Slot 1: Ruby MRI sender. Note: msg holds target_zend_pid << 1 | 1, state holds seed (5).
    // Computes prod = state * 3 (MRI physics), converts prod -> Zend IS_LONG, sends to msg_pid!
    // (For clean Ruby MRI test without bitshift syntax, pass precomputed target_pid via raw helper.)
    // Wait: let's compile Ruby MRI actor (slot 3, collector) & PHP Zend actor (slot 2) from source text,
    // plus Slot 1 in IR calling helper_mri_to_zend & helper_send directly!
    let zend_code = "\
HEADER 3 2
RECV 0 0
RECV 1 1
ADD 2 $0 $1
RETURN $2
";
    sys.paint_zend_actor(2, "php:8.4:Zend#add", zend_code, 1, CoatQuality::Sealed)
        .expect("paint zend actor");

    let ruby_collector_yarv = "\
HEADER 2 2
GETLOCAL 4
GETLOCAL 3
OPT_PLUS
LEAVE
";
    sys.paint_yarv_actor(
        3,
        "ruby:4.0:Collector#acc",
        ruby_collector_yarv,
        1,
        CoatQuality::Sealed,
    )
    .expect("paint ruby collector");

    // Spawn Ruby collector (slot 3, state = int2fix(100)) & PHP Zend worker (slot 2, state = zend_long(27)).
    let collector_pid = sys.spawn(3, int2fix(100));
    let zend_pid = sys.spawn(2, zend_long(27));

    // Slot 1: Ruby bridge actor -> takes Fixnum msg `x`, converts to Zend, sends to zend_pid.
    let mut b1 = IrBuilder::new();
    let _st = b1.param(0);
    let mri_msg = b1.param(1);
    let three = b1.const_i64(int2fix(3));
    let mri_prod = {
        let cat_mri = red_compiler::RuntimeCatalog::mri_builtin().expect("mri catalog");
        cat_mri
            .splice_handler(&mut b1, "mul", &[mri_msg, three])
            .expect("splice mri mul")
    };
    let z_val = b1.call_helper(ACTOR_HELPER_MRI_TO_ZEND, mri_prod, three);
    let target = b1.const_i64(zend_pid.0 as i64);
    let _sent = b1.call_helper(ACTOR_HELPER_SEND, target, z_val);
    b1.ret(mri_prod);
    let k1 = SlotKey::from_parts("polyglot:bridge", b"b1", 1);
    sys.paint_actor_ir(1, k1, CoatQuality::Sealed, &b1.build().unwrap())
        .expect("paint bridge");

    let bridge_pid = sys.spawn(1, int2fix(0));
    assert!(sys.send(ActorId(0), bridge_pid, int2fix(5))); // 5 * 3 = 15 (MRI) -> sends zend_long(15) to PHP actor
    assert!(sys.wait_idle(Duration::from_secs(2)));

    // PHP Zend actor added zend_long(27) + zend_long(15) = zend_long(42)!
    let z_state = sys.actor_state(zend_pid).expect("zend state");
    assert_eq!(zend_as_long(z_state), 42);

    // Slot 4: PHP forwarder actor -> converts z_state from Zend to MRI Fixnum and sends to Ruby collector!
    let mut b4 = IrBuilder::new();
    let _s4 = b4.param(0);
    let z_msg = b4.param(1);
    let zero = b4.const_i64(0);
    let m_val = b4.call_helper(ACTOR_HELPER_ZEND_TO_MRI, z_msg, zero);
    let c_tgt = b4.const_i64(collector_pid.0 as i64);
    let _ = b4.call_helper(ACTOR_HELPER_SEND, c_tgt, m_val);
    b4.ret(m_val);
    let k4 = SlotKey::from_parts("polyglot:z2m", b"b4", 1);
    sys.paint_actor_ir(4, k4, CoatQuality::Sealed, &b4.build().unwrap())
        .expect("paint z2m");

    let z2m_pid = sys.spawn(4, 0);
    assert!(sys.send(ActorId(0), z2m_pid, z_state));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    // Ruby collector started at 100, received MRI Fixnum(42) from PHP Zend -> 142!
    assert_eq!(sys.actor_state(collector_pid).map(fix2int), Some(142));
}
