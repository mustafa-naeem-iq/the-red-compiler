use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use red_compiler::{
    intern_symbol, ActorId, ActorStatus, ActorSystem, CoatQuality, DetachedValue, ExitReason,
    IrBuilder, NifKind, RedValue, RestartStrategy, SlotKey, ACTOR_HELPER_ARR_NEW,
    ACTOR_HELPER_ARR_PUSH, ACTOR_HELPER_CRASH, ACTOR_HELPER_NIF_CALL_ASYNC, ACTOR_HELPER_PUSH_ARG,
    ACTOR_HELPER_STR_FROM_SYM, ACTOR_HELPER_TCP_CLOSE, ACTOR_HELPER_TCP_CONNECT,
    ACTOR_HELPER_TCP_WRITE, RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, ext: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_nif_{}_{}_{}.{}",
            name,
            std::process::id(),
            id,
            ext
        ));
        let _ = std::fs::remove_file(&p);
        Self(p)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let wal = PathBuf::from(format!("{}-wal", self.0.display()));
        let shm = PathBuf::from(format!("{}-shm", self.0.display()));
        let _ = std::fs::remove_file(wal);
        let _ = std::fs::remove_file(shm);
    }
}

#[test]
fn test_sqlite_nif_sync_and_async_dirty_pool() {
    let slab = TempFile::new("sqlite_slab", "red.dust");
    let db_file = TempFile::new("sqlite_db", "sqlite3");
    let sys = ActorSystem::open(&slab.0, 16, 128 * 1024, 2, 1000).expect("open");

    let ver = sys
        .nif_call_sync("sqlite_version", &[])
        .expect("sqlite_version");
    assert!(matches!(ver, DetachedValue::Str(ref s) if !s.is_empty()));

    let db_path = db_file.0.to_string_lossy().into_owned();
    let db_id = sys
        .nif_call_sync("sqlite_open", &[DetachedValue::Str(db_path)])
        .expect("sqlite_open");

    sys.nif_call_sync(
        "sqlite_exec",
        &[
            db_id.clone(),
            DetachedValue::Str(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);".to_string(),
            ),
        ],
    )
    .expect("create table");

    for (name, qty) in [("red-ir", 10), ("red-dust", 25)] {
        let rows = sys
            .nif_call_sync(
                "sqlite_query",
                &[
                    db_id.clone(),
                    DetachedValue::Str("INSERT INTO items (name, qty) VALUES (?, ?);".to_string()),
                    DetachedValue::Str(name.to_string()),
                    DetachedValue::Imm(RedValue::from_int(qty).0),
                ],
            )
            .expect("insert");
        assert_eq!(rows, DetachedValue::Array(vec![]));
    }

    // Slot 0: on trigger -> async sqlite_query with tag :db_done; on reply array -> store into state.
    let sym_nif = intern_symbol("sqlite_query");
    let sym_sql = intern_symbol("SELECT id, name, qty FROM items ORDER BY id ASC;");
    let sym_tag = intern_symbol("db_done");

    let mut b = IrBuilder::new();
    let _state = b.param(0);
    let msg = b.param(1);
    let zero = b.const_i64(0);
    let db_const = match db_id {
        DetachedValue::Imm(raw) => b.const_i64(raw),
        _ => panic!("expected imm db_id"),
    };
    let c_true = b.const_i64(RED_TRUE);
    let l_query = b.new_label();
    let l_reply = b.new_label();
    b.branch_eq(msg, c_true, l_query, l_reply);

    b.bind_label(l_query);
    let nif_sym_v = b.const_i64(RedValue::from_symbol(sym_nif).0);
    let sql_sym_v = b.const_i64(RedValue::from_symbol(sym_sql).0);
    let sql_str = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, sql_sym_v, zero);
    let args = b.call_helper(ACTOR_HELPER_ARR_NEW, zero, zero);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, args, db_const);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, args, sql_str);
    let tag_v = b.const_i64(RedValue::from_symbol(sym_tag).0);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, tag_v, zero);
    let _ = b.call_helper(ACTOR_HELPER_NIF_CALL_ASYNC, nif_sym_v, args);
    let pending_sym = b.const_i64(RedValue::from_symbol(intern_symbol("pending")).0);
    b.ret(pending_sym);

    b.bind_label(l_reply);
    b.ret(msg);

    let ir = b.build().expect("ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("nif_test::sql_actor", b"v1", 1),
        CoatQuality::Sealed,
        &ir,
    )
    .expect("paint");

    let pid = sys.spawn(0, RED_NIL);
    assert!(sys.send(ActorId(0), pid, RED_TRUE));
    assert!(sys.wait_idle(Duration::from_secs(3)));

    let st = sys.actor_detached_state(pid).expect("state");
    let DetachedValue::Array(pair) = st else {
        panic!("expected [tag, rows], got {st:?}");
    };
    assert_eq!(
        pair[0],
        DetachedValue::Imm(RedValue::from_symbol(sym_tag).0)
    );
    let expected_rows = DetachedValue::Array(vec![
        DetachedValue::Map(vec![
            (
                DetachedValue::Str("id".into()),
                DetachedValue::Imm(RedValue::from_int(1).0),
            ),
            (
                DetachedValue::Str("name".into()),
                DetachedValue::Str("red-ir".into()),
            ),
            (
                DetachedValue::Str("qty".into()),
                DetachedValue::Imm(RedValue::from_int(10).0),
            ),
        ]),
        DetachedValue::Map(vec![
            (
                DetachedValue::Str("id".into()),
                DetachedValue::Imm(RedValue::from_int(2).0),
            ),
            (
                DetachedValue::Str("name".into()),
                DetachedValue::Str("red-dust".into()),
            ),
            (
                DetachedValue::Str("qty".into()),
                DetachedValue::Imm(RedValue::from_int(25).0),
            ),
        ]),
    ]);
    assert_eq!(pair[1], expected_rows);

    let closed = sys
        .nif_call_sync("sqlite_close", &[db_id])
        .expect("sqlite_close");
    assert_eq!(closed, DetachedValue::Imm(RED_TRUE));
    let metrics = sys.metrics();
    assert!(metrics.nif_sync_calls >= 5);
    assert_eq!(metrics.nif_async_calls, 1);
}

#[test]
fn test_dirty_io_nif_does_not_block_actor_workers() {
    let slab = TempFile::new("dirty_nonblock", "red.dust");
    // Single scheduler worker thread proves blocking dirty NIF runs on Dirty-I/O pool, not worker!
    let sys = ActorSystem::open(&slab.0, 8, 64 * 1024, 1, 1000).expect("open");

    let slow_finished = Arc::new(AtomicBool::new(false));
    let slow_flag = Arc::clone(&slow_finished);
    sys.register_nif(
        "slow_blocking_nif",
        NifKind::DirtyIo,
        Arc::new(move |_| {
            thread::sleep(Duration::from_millis(120));
            slow_flag.store(true, Ordering::Release);
            Ok(DetachedValue::Imm(RedValue::from_int(999).0))
        }),
    );

    // Slot 0: echo/store async NIF result when received
    let sym_slow = intern_symbol("slow_blocking_nif");
    let mut sb = IrBuilder::new();
    let _s = sb.param(0);
    let m = sb.param(1);
    let zero = sb.const_i64(0);
    let nil = sb.const_i64(RED_NIL);
    let c_true = sb.const_i64(RED_TRUE);
    let l_kick = sb.new_label();
    let l_done = sb.new_label();
    sb.branch_eq(m, c_true, l_kick, l_done);
    sb.bind_label(l_kick);
    let nif_v = sb.const_i64(RedValue::from_symbol(sym_slow).0);
    let _ = sb.call_helper(ACTOR_HELPER_PUSH_ARG, nil, zero);
    let _ = sb.call_helper(ACTOR_HELPER_NIF_CALL_ASYNC, nif_v, nil);
    sb.ret(zero);
    sb.bind_label(l_done);
    sb.ret(m);
    let slow_ir = sb.build().expect("slow ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("nif_test::slow", b"v1", 1),
        CoatQuality::Sealed,
        &slow_ir,
    )
    .expect("paint slow");

    // Slot 1: fast counter (state = state + msg)
    let mut fb = IrBuilder::new();
    let f_state = fb.param(0);
    let f_msg = fb.param(1);
    let one = fb.const_i64(1);
    let adj = fb.sub(f_state, one);
    let next = fb.add(adj, f_msg);
    fb.ret(next);
    let fast_ir = fb.build().expect("fast ir");
    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("nif_test::fast", b"v1", 1),
        CoatQuality::Sealed,
        &fast_ir,
    )
    .expect("paint fast");

    let slow_pid = sys.spawn(0, RED_NIL);
    let fast_pid = sys.spawn(1, RedValue::from_int(0).0);

    assert!(sys.send(ActorId(0), slow_pid, RED_TRUE));
    for _ in 0..500 {
        assert!(sys.send(ActorId(0), fast_pid, RedValue::from_int(1).0));
    }

    // Wait for fast actor ONLY, asserting it completes long before slow_blocking_nif finishes.
    let expected_fast = RedValue::from_int(500).0;
    let t0 = Instant::now();
    while sys.actor_state(fast_pid) != Some(expected_fast) {
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "fast actor stalled waiting on dirty NIF"
        );
        thread::yield_now();
    }
    assert!(
        !slow_finished.load(Ordering::Acquire),
        "fast actor should have finished while slow NIF was still sleeping"
    );

    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert!(slow_finished.load(Ordering::Acquire));
    assert_eq!(sys.actor_state(slow_pid), Some(RedValue::from_int(999).0));
}

#[test]
fn test_one_for_all_supervisor_group_and_named_registry() {
    let slab = TempFile::new("one_for_all", "red.dust");
    let sys = ActorSystem::open(&slab.0, 16, 64 * 1024, 2, 1000).expect("open");

    // Worker slot: if msg == -1 -> crash(42); else state = msg.
    let mut b = IrBuilder::new();
    let _st = b.param(0);
    let msg = b.param(1);
    let zero = b.const_i64(0);
    let crash_trigger = b.const_i64(-1);
    let l_crash = b.new_label();
    let l_ok = b.new_label();
    b.branch_eq(msg, crash_trigger, l_crash, l_ok);
    b.bind_label(l_crash);
    let code = b.const_i64(42);
    let aborted = b.call_helper(ACTOR_HELPER_CRASH, code, zero);
    b.ret(aborted);
    b.bind_label(l_ok);
    b.ret(msg);
    let ir = b.build().expect("worker ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("sup_test::worker", b"v1", 1),
        CoatQuality::Sealed,
        &ir,
    )
    .expect("paint");

    // Observer slot 1: collects monitor DOWN messages into state.
    let mut ob = IrBuilder::new();
    let _ost = ob.param(0);
    let omsg = ob.param(1);
    ob.ret(omsg);
    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("sup_test::obs", b"v1", 1),
        CoatQuality::Sealed,
        &ob.build().expect("obs ir"),
    )
    .expect("paint obs");

    let observer = sys.spawn(1, RED_NIL);
    let init_a = RedValue::from_int(10).0;
    let init_b = RedValue::from_int(20).0;
    let (_gid, pids) =
        sys.spawn_supervisor_group(RestartStrategy::OneForAll, &[(0, init_a), (0, init_b)], 1);
    let pid_a = pids[0];
    let pid_b = pids[1];

    let sym_a = intern_symbol("worker_a");
    let sym_b = intern_symbol("worker_b");
    assert!(sys.register_name(sym_a, pid_a));
    assert!(sys.register_name(sym_b, pid_b));
    assert_eq!(sys.whereis(sym_a), Some(pid_a));
    assert_eq!(sys.whereis(sym_b), Some(pid_b));
    assert!(sys.monitor(observer, pid_b));

    // Mutate both workers' states away from init_a/init_b.
    assert!(sys.send(ActorId(0), pid_a, RedValue::from_int(111).0));
    assert!(sys.send(ActorId(0), pid_b, RedValue::from_int(222).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.actor_state(pid_a), Some(RedValue::from_int(111).0));
    assert_eq!(sys.actor_state(pid_b), Some(RedValue::from_int(222).0));

    // First crash of pid_a -> OneForAll restarts BOTH pid_a and pid_b back to init_a/init_b.
    assert!(sys.send(ActorId(0), pid_a, -1));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.metrics().supervisor_restarts, 1);
    assert_eq!(sys.actor_status(pid_a), Some(ActorStatus::Waiting));
    assert_eq!(sys.actor_status(pid_b), Some(ActorStatus::Waiting));
    assert_eq!(sys.actor_state(pid_a), Some(init_a));
    assert_eq!(sys.actor_state(pid_b), Some(init_b));
    // Still registered while restarted and alive.
    assert_eq!(sys.whereis(sym_a), Some(pid_a));
    assert_eq!(sys.whereis(sym_b), Some(pid_b));

    // Second crash exhausts max_restarts=1 -> both die, DOWN hits observer, registry cleared.
    assert!(sys.send(ActorId(0), pid_a, -1));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_status(pid_a),
        Some(ActorStatus::Dead(ExitReason::Crashed(42)))
    );
    assert_eq!(
        sys.actor_status(pid_b),
        Some(ActorStatus::Dead(ExitReason::Crashed(42)))
    );
    assert_eq!(
        sys.actor_state(observer),
        Some(ActorSystem::down_message(pid_b))
    );
    assert_eq!(sys.whereis(sym_a), None);
    assert_eq!(sys.whereis(sym_b), None);
}

#[test]
fn test_tcp_connect_and_listen_actor_to_actor() {
    let slab = TempFile::new("tcp_connect", "red.dust");
    let sys = ActorSystem::open(&slab.0, 16, 128 * 1024, 2, 1000).expect("open");

    // Slot 0: server connection echo actor.
    let mut sb = IrBuilder::new();
    let sock_id = sb.param(0);
    let msg = sb.param(1);
    let nil = sb.const_i64(RED_NIL);
    let zero = sb.const_i64(0);
    let l_eof = sb.new_label();
    let l_data = sb.new_label();
    sb.branch_eq(msg, nil, l_eof, l_data);
    sb.bind_label(l_data);
    let _ = sb.call_helper(ACTOR_HELPER_TCP_WRITE, sock_id, msg);
    let _ = sb.call_helper(ACTOR_HELPER_TCP_CLOSE, sock_id, zero);
    sb.ret(sock_id);
    sb.bind_label(l_eof);
    let _ = sb.call_helper(ACTOR_HELPER_TCP_CLOSE, sock_id, zero);
    sb.ret(sock_id);
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("tcp_c2s::server", b"v1", 1),
        CoatQuality::Sealed,
        &sb.build().expect("server ir"),
    )
    .expect("paint server");

    let (lid, addr) = sys.tcp_listen_spawn("127.0.0.1:0", 0).expect("listen");
    let addr_sym = intern_symbol(&addr.to_string());
    let ping_sym = intern_symbol("ping-over-tcp-connect");

    // Slot 1: client actor connects with ACTOR_HELPER_TCP_CONNECT, writes ping, stores reply.
    let mut cb = IrBuilder::new();
    let _cst = cb.param(0);
    let cmsg = cb.param(1);
    let czero = cb.const_i64(0);
    let cnil = cb.const_i64(RED_NIL);
    let c_true = cb.const_i64(RED_TRUE);
    let l_start = cb.new_label();
    let l_recv = cb.new_label();
    cb.branch_eq(cmsg, c_true, l_start, l_recv);

    cb.bind_label(l_start);
    let asym = cb.const_i64(RedValue::from_symbol(addr_sym).0);
    let astr = cb.call_helper(ACTOR_HELPER_STR_FROM_SYM, asym, czero);
    let csock = cb.call_helper(ACTOR_HELPER_TCP_CONNECT, astr, czero);
    let psym = cb.const_i64(RedValue::from_symbol(ping_sym).0);
    let pstr = cb.call_helper(ACTOR_HELPER_STR_FROM_SYM, psym, czero);
    let _ = cb.call_helper(ACTOR_HELPER_TCP_WRITE, csock, pstr);
    cb.ret(cnil);

    cb.bind_label(l_recv);
    let l_eof_c = cb.new_label();
    let l_store = cb.new_label();
    cb.branch_eq(cmsg, cnil, l_eof_c, l_store);
    cb.bind_label(l_store);
    cb.ret(cmsg);
    cb.bind_label(l_eof_c);
    cb.ret(_cst);

    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("tcp_c2s::client", b"v1", 1),
        CoatQuality::Sealed,
        &cb.build().expect("client ir"),
    )
    .expect("paint client");

    let client = sys.spawn(1, RED_NIL);
    assert!(sys.send(ActorId(0), client, RED_TRUE));

    let t0 = Instant::now();
    while !matches!(
        sys.actor_detached_state(client),
        Some(DetachedValue::FrozenBin(_))
    ) && t0.elapsed() < Duration::from_secs(2)
    {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_detached_state(client),
        Some(DetachedValue::FrozenBin(Arc::from(
            b"ping-over-tcp-connect".as_slice()
        )))
    );
    assert!(sys.tcp_close(lid));
}
