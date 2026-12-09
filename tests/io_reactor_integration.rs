use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use red_compiler::{
    intern_symbol, ActorId, ActorStatus, ActorSystem, CoatQuality, DetachedValue, ExitReason,
    IrBuilder, RedValue, SlotKey, ACTOR_HELPER_ARR_NEW, ACTOR_HELPER_ARR_PUSH, ACTOR_HELPER_CRASH,
    ACTOR_HELPER_PUSH_ARG, ACTOR_HELPER_SEND_AFTER, ACTOR_HELPER_STR_CONTAINS,
    ACTOR_HELPER_STR_FROM_SYM, ACTOR_HELPER_TCP_CLOSE, ACTOR_HELPER_TCP_WRITE, RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_io_{}_{}_{}.red.dust",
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
fn test_send_after_non_blocking_timers() {
    let tmp = TempSlab::new("timers");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    // Slot 0: collector actor accumulates incoming ints into a per-actor Array state.
    let mut cb = IrBuilder::new();
    let c_state = cb.param(0);
    let c_msg = cb.param(1);
    let c_nil = cb.const_i64(RED_NIL);
    let c_zero = cb.const_i64(0);
    let acc = cb.new_vreg();
    cb.mov(acc, c_state);
    let l_init = cb.new_label();
    let l_ready = cb.new_label();
    cb.branch_eq(acc, c_nil, l_init, l_ready);
    cb.bind_label(l_init);
    let allocated = cb.call_helper(ACTOR_HELPER_ARR_NEW, c_zero, c_zero);
    cb.mov(acc, allocated);
    cb.bind_label(l_ready);
    let _ = cb.call_helper(ACTOR_HELPER_ARR_PUSH, acc, c_msg);
    cb.ret(acc);
    let collect_ir = cb.build().expect("collect ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("io_test::collector", b"v1", 1),
        CoatQuality::Sealed,
        &collect_ir,
    )
    .expect("paint collector");

    // Slot 1: timer-scheduler actor uses ACTOR_HELPER_SEND_AFTER(25ms, target_pid) -> payload = state+100.
    let mut tb = IrBuilder::new();
    let t_state = tb.param(0);
    let t_target = tb.param(1);
    let c_zero2 = tb.const_i64(0);
    let delta = tb.const_i64(200);
    let payload_val = tb.add(t_state, delta); // Fixnum(x + 100) since Fixnum(x)=2x+1
    let _ = tb.call_helper(ACTOR_HELPER_PUSH_ARG, payload_val, c_zero2);
    let delay = tb.const_i64(RedValue::from_int(30).0);
    let ok = tb.call_helper(ACTOR_HELPER_SEND_AFTER, delay, t_target);
    tb.ret(ok);
    let timer_ir = tb.build().expect("timer ir");
    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("io_test::timer_sched", b"v1", 1),
        CoatQuality::Sealed,
        &timer_ir,
    )
    .expect("paint timer_sched");

    let collector = sys.spawn(0, RED_NIL);
    let scheduler = sys.spawn(1, RedValue::from_int(7).0);

    // Send immediate message 1, schedule 60ms timer = 3, and trigger compiled actor 30ms timer = 107.
    assert!(sys.send(ActorId(0), collector, RedValue::from_int(1).0));
    sys.send_after(
        ActorId(0),
        collector,
        Duration::from_millis(65),
        RedValue::from_int(3).0,
    );
    assert!(sys.send(ActorId(0), scheduler, collector.0 as i64));

    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.actor_state(scheduler), Some(RED_TRUE));

    // Wait enough time for both 30ms and 65ms timers to fire.
    let start = Instant::now();
    while sys.io_metrics().timers_fired < 2 && start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(sys.wait_idle(Duration::from_secs(2)));

    let metrics = sys.io_metrics();
    assert_eq!(metrics.timers_scheduled, 2);
    assert_eq!(metrics.timers_fired, 2);

    assert_eq!(
        sys.actor_detached_state(collector),
        Some(DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(1).0),
            DetachedValue::Imm(RedValue::from_int(107).0),
            DetachedValue::Imm(RedValue::from_int(3).0),
        ]))
    );
}

#[test]
fn test_async_tcp_echo_50_concurrent_clients() {
    let tmp = TempSlab::new("tcp_echo");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 4, 1000).expect("open");

    // Connection actor: state = sock_id (Fixnum), msg = FrozenBin chunk (or RED_NIL on EOF).
    let mut b = IrBuilder::new();
    let sock_id = b.param(0);
    let msg = b.param(1);
    let nil = b.const_i64(RED_NIL);
    let zero = b.const_i64(0);
    let l_eof = b.new_label();
    let l_data = b.new_label();
    b.branch_eq(msg, nil, l_eof, l_data);

    b.bind_label(l_data);
    let _ = b.call_helper(ACTOR_HELPER_TCP_WRITE, sock_id, msg);
    let _ = b.call_helper(ACTOR_HELPER_TCP_CLOSE, sock_id, zero);
    b.ret(sock_id);

    b.bind_label(l_eof);
    let _ = b.call_helper(ACTOR_HELPER_TCP_CLOSE, sock_id, zero);
    b.ret(sock_id);

    let echo_ir = b.build().expect("echo ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("io_test::tcp_echo", b"v1", 1),
        CoatQuality::Sealed,
        &echo_ir,
    )
    .expect("paint echo");

    let (listener_id, addr) = sys
        .tcp_listen_spawn("127.0.0.1:0", 0)
        .expect("tcp_listen_spawn");
    assert_eq!(sys.io_metrics().active_listeners, 1);

    let mut threads = Vec::with_capacity(50);
    for i in 0..50 {
        threads.push(thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).expect("connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("timeout");
            let payload = format!("echo-client-{i}-payload");
            stream.write_all(payload.as_bytes()).expect("write");
            let mut resp = Vec::new();
            stream.read_to_end(&mut resp).expect("read_to_end");
            assert_eq!(String::from_utf8(resp).unwrap(), payload);
        }));
    }

    for t in threads {
        t.join().expect("client thread");
    }

    assert!(sys.wait_idle(Duration::from_secs(2)));
    let m = sys.io_metrics();
    assert_eq!(m.tcp_accepts, 50);
    assert!(m.tcp_bytes_read >= 50 * 15);
    assert!(m.tcp_bytes_written >= 50 * 15);
    assert!(sys.tcp_close(listener_id));
}

#[test]
fn test_tcp_client_actor_crash_isolation() {
    let tmp = TempSlab::new("tcp_crash");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    let sym_crash_pat = intern_symbol("CRASH");
    let sym_ok_resp = intern_symbol("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");

    let mut b = IrBuilder::new();
    let sock_id = b.param(0);
    let msg = b.param(1);
    let nil = b.const_i64(RED_NIL);
    let zero = b.const_i64(0);
    let l_eof = b.new_label();
    let l_data = b.new_label();
    b.branch_eq(msg, nil, l_eof, l_data);

    b.bind_label(l_data);
    let sym_c = b.const_i64(RedValue::from_symbol(sym_crash_pat).0);
    let pat = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, sym_c, zero);
    let is_poison = b.call_helper(ACTOR_HELPER_STR_CONTAINS, msg, pat);
    let c_true = b.const_i64(RED_TRUE);
    let l_crash = b.new_label();
    let l_reply = b.new_label();
    b.branch_eq(is_poison, c_true, l_crash, l_reply);

    b.bind_label(l_crash);
    let code = b.const_i64(99);
    let aborted = b.call_helper(ACTOR_HELPER_CRASH, code, zero);
    b.ret(aborted);

    b.bind_label(l_reply);
    let sym_ok = b.const_i64(RedValue::from_symbol(sym_ok_resp).0);
    let resp = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, sym_ok, zero);
    let _ = b.call_helper(ACTOR_HELPER_TCP_WRITE, sock_id, resp);
    let _ = b.call_helper(ACTOR_HELPER_TCP_CLOSE, sock_id, zero);
    b.ret(sock_id);

    b.bind_label(l_eof);
    let _ = b.call_helper(ACTOR_HELPER_TCP_CLOSE, sock_id, zero);
    b.ret(sock_id);

    let ir = b.build().expect("crash ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("io_test::crash_isolated", b"v1", 1),
        CoatQuality::Sealed,
        &ir,
    )
    .expect("paint");

    let (listener_id, addr) = sys.tcp_listen_spawn("127.0.0.1:0", 0).expect("listen");

    // 1. Send poison request -> actor crashes, socket closes without hanging client.
    let mut bad = TcpStream::connect(addr).expect("connect bad");
    bad.set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    bad.write_all(b"PLEASE CRASH NOW").expect("write bad");
    let mut bad_buf = Vec::new();
    let _ = bad.read_to_end(&mut bad_buf);
    assert!(bad_buf.is_empty());

    // 2. Healthy client immediately succeeds on the same listener.
    let mut good = TcpStream::connect(addr).expect("connect good");
    good.set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    good.write_all(b"GET /ok HTTP/1.1\r\n\r\n")
        .expect("write good");
    let mut good_buf = Vec::new();
    good.read_to_end(&mut good_buf).expect("read good");
    assert_eq!(
        String::from_utf8(good_buf).unwrap(),
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK"
    );

    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.metrics().crashes, 1);
    assert_eq!(
        sys.actor_status(ActorId(1)),
        Some(ActorStatus::Dead(ExitReason::Crashed(99)))
    );
    assert!(sys.tcp_close(listener_id));
}

#[test]
fn test_reactor_clean_shutdown_no_hang() {
    let tmp = TempSlab::new("shutdown");
    let sys = ActorSystem::open(&tmp.0, 8, 64 * 1024, 2, 1000).expect("open");
    let (_lid, _addr) = sys.tcp_listen_spawn("127.0.0.1:0", 0).expect("listen");
    let a = sys.spawn(0, RED_NIL);
    sys.send_after(ActorId(0), a, Duration::from_secs(60), 1);

    let t0 = Instant::now();
    drop(sys);
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "reactor drop took {:?}",
        t0.elapsed()
    );
}
