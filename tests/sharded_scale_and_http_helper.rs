use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorId, ActorStatus, ActorSystem, CoatQuality,
    DetachedValue, ExitReason, IrBuilder, RedValue, SlotKey, ACTOR_HELPER_TCP_CLOSE,
    ACTOR_HELPER_TCP_WRITE, RED_FALSE, RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_sharded_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn map_get<'a>(val: &'a DetachedValue, key: &str) -> Option<&'a DetachedValue> {
    let DetachedValue::Map(entries) = val else {
        return None;
    };
    entries.iter().find_map(|(k, v)| match k {
        DetachedValue::Str(s) if s == key => Some(v),
        _ => None,
    })
}

fn map_sorted(val: &DetachedValue) -> DetachedValue {
    match val {
        DetachedValue::Map(entries) => {
            let mut items: Vec<(DetachedValue, DetachedValue)> = entries
                .iter()
                .map(|(k, v)| (map_sorted(k), map_sorted(v)))
                .collect();
            items.sort_by(|(ka, _), (kb, _)| format!("{ka:?}").cmp(&format!("{kb:?}")));
            DetachedValue::Map(items)
        }
        DetachedValue::Array(xs) => DetachedValue::Array(xs.iter().map(map_sorted).collect()),
        other => other.clone(),
    }
}

#[test]
fn test_sharded_actor_table_and_work_stealing_concurrent() {
    let dir = TempDir::new("actors");
    let slab = dir.0.join("actors.red.dust");
    let sys = ActorSystem::open(&slab, 16, 128 * 1024, 4, 500).expect("open");
    assert_eq!(sys.io_reactor_shards(), 4);
    assert_eq!(sys.actor_count(), 0);

    // Slot 0: accumulator actor (state += msg)
    let mut b = IrBuilder::new();
    let state = b.param(0);
    let msg = b.param(1);
    let s_int = b.sar_imm(state, 1);
    let m_int = b.sar_imm(msg, 1);
    let sum = b.add(s_int, m_int);
    let sh = b.shl_imm(sum, 1);
    let one = b.const_i64(1);
    let tagged = b.add(sh, one);
    b.ret(tagged);
    let ir = b.build().expect("ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("sharded::acc", b"v1", 1),
        CoatQuality::Sealed,
        &ir,
    )
    .expect("paint");

    let threads = 4usize;
    let per_thread = 500usize;
    let total = threads * per_thread;

    let mut handles = Vec::new();
    for _ in 0..threads {
        let s = Arc::clone(&sys);
        handles.push(thread::spawn(move || {
            let mut pids = Vec::with_capacity(per_thread);
            for i in 0..per_thread {
                let pid = s.spawn(0, RedValue::from_int(0).0);
                assert!(s.send(ActorId(0), pid, RedValue::from_int((i as i64) + 1).0));
                assert!(s.send(ActorId(0), pid, RedValue::from_int(10).0));
                pids.push(pid);
            }
            pids
        }));
    }

    let mut all_pids = Vec::with_capacity(total);
    for h in handles {
        all_pids.extend(h.join().expect("join"));
    }

    assert_eq!(sys.actor_count(), total);
    assert!(sys.wait_idle(Duration::from_secs(10)));

    let mut expected_total_state = 0i64;
    for pid in &all_pids {
        let st = RedValue(sys.actor_state(*pid).expect("state"))
            .as_int()
            .expect("int");
        expected_total_state += st;
    }
    let expected_sum: i64 = (threads as i64)
        * (0..per_thread as i64)
            .map(|i| (i + 1) + 10)
            .sum::<i64>();
    assert_eq!(expected_total_state, expected_sum);

    // Kill half of the actors and confirm Dead status while actor_count tracks live actors only.
    for pid in all_pids.iter().take(total / 2) {
        assert!(sys.kill(*pid));
        assert_eq!(sys.actor_status(*pid), Some(ActorStatus::Dead(ExitReason::Killed)));
    }
    assert_eq!(sys.actor_count(), total - total / 2);
}

#[test]
fn test_dead_actors_evicted_and_tombstone_ring_bounded() {
    let dir = TempDir::new("dead_ring");
    let slab = dir.0.join("dead_ring.red.dust");
    let sys = ActorSystem::open(&slab, 16, 128 * 1024, 4, 500).expect("open");

    let mut b = IrBuilder::new();
    let state = b.param(0);
    let _msg = b.param(1);
    b.ret(state);
    let ir = b.build().expect("ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("sharded::noop", b"v1", 1),
        CoatQuality::Sealed,
        &ir,
    )
    .expect("paint");

    let total = 6_000usize;
    let mut pids = Vec::with_capacity(total);
    for _ in 0..total {
        let pid = sys.spawn(0, RedValue::from_int(0).0);
        assert!(sys.kill(pid));
        pids.push(pid);
    }

    assert!(sys.wait_idle(Duration::from_secs(10)));
    assert_eq!(sys.actor_count(), 0);
    assert_eq!(
        sys.actor_status(*pids.last().unwrap()),
        Some(ActorStatus::Dead(ExitReason::Killed))
    );
    assert_eq!(sys.actor_status(pids[0]), None);
}

#[test]
fn test_sharded_io_reactor_concurrent_echo_and_close_for_owner() {
    let dir = TempDir::new("io");
    let slab = dir.0.join("io.red.dust");
    let sys = ActorSystem::open(&slab, 16, 128 * 1024, 4, 1000).expect("open");
    assert_eq!(sys.io_reactor_shards(), 4);

    // Slot 0: per-connection echo actor; state holds SocketId (tagged fixnum).
    // If msg is nil (EOF), close socket; else echo FrozenBin back.
    let mut b = IrBuilder::new();
    let sock = b.param(0);
    let msg = b.param(1);
    let nil = b.const_i64(RED_NIL);
    let zero = b.const_i64(0);
    let l_eof = b.new_label();
    let l_data = b.new_label();
    b.branch_eq(msg, nil, l_eof, l_data);
    b.bind_label(l_eof);
    let _ = b.call_helper(ACTOR_HELPER_TCP_CLOSE, sock, zero);
    b.ret(sock);
    b.bind_label(l_data);
    let _ = b.call_helper(ACTOR_HELPER_TCP_WRITE, sock, msg);
    b.ret(sock);
    let ir = b.build().expect("ir");
    sys.paint_actor_ir(
        0,
        SlotKey::from_parts("sharded::echo", b"v1", 1),
        CoatQuality::Sealed,
        &ir,
    )
    .expect("paint");

    let (_lid, addr) = sys.tcp_listen_spawn("127.0.0.1:0", 0).expect("listen");
    let num_conns = 32usize;
    let msgs_per_conn = 25usize;

    let mut handles = Vec::new();
    for c in 0..num_conns {
        handles.push(thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).expect("connect");
            stream.set_nodelay(true).expect("nodelay");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            for m in 0..msgs_per_conn {
                let payload = format!("conn-{c}-msg-{m}\n");
                stream.write_all(payload.as_bytes()).expect("write");
                let mut buf = vec![0u8; payload.len()];
                stream.read_exact(&mut buf).expect("read");
                assert_eq!(buf, payload.as_bytes());
            }
        }));
    }

    for h in handles {
        h.join().expect("client join");
    }

    // Verify all connections drain cleanly after clients close.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let m = sys.io_metrics();
        if m.active_conns == 0 && m.tcp_accepts >= num_conns as u64 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for active_conns to drain: {m:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Verify close_for_owner cleans up a notify-mode listener and client socket across shards.
    let owner = sys.spawn(0, RedValue::from_int(0).0);
    let (_lid2, addr2) = sys.tcp_listen_notify("127.0.0.1:0", owner).expect("listen2");
    let _client_sock = sys
        .tcp_connect(&addr2.to_string(), owner)
        .expect("tcp_connect");
    let m_before = sys.io_metrics();
    assert!(m_before.active_listeners >= 2);
    assert!(m_before.active_conns >= 1);
    assert!(sys.kill(owner));
    let m_after = sys.io_metrics();
    assert_eq!(m_after.active_listeners, m_before.active_listeners - 1);
    assert!(m_after.active_conns < m_before.active_conns);
}

#[test]
fn test_direct_http_parse_helpers_parity_and_warm_reload() {
    let dir = TempDir::new("http_helper");
    let slab = dir.0.join("http.red.dust");

    let src = r#"
def main(state, raw_cases)
  results = []
  i = 0
  while i < raw_cases.length
    raw = raw_cases[i]
    h_stream = http_parse_stream(raw)
    n_stream = nif_call("http_parse_stream", [raw])
    h_req = http_parse_request(raw)
    n_req = nif_call("http_parse_request", [raw])
    results.push([h_stream, n_stream, h_req, n_req])
    i = i + 1
  end
  results
end
"#;

    let cases = vec![
        // 1. Simple complete GET with keep-alive default (HTTP/1.1)
        "GET /hello/world?foo=bar+baz&x=%2F1 HTTP/1.1\r\nHost: localhost\r\nUser-Agent: red\r\n\r\n",
        // 2. Incomplete headers
        "GET /partial HTTP/1.1\r\nHost: local",
        // 3. Pipelined two requests
        "GET /one HTTP/1.1\r\nHost: a\r\n\r\nGET /two HTTP/1.1\r\nHost: b\r\n\r\n",
        // 4. Chunked body with keep-alive false
        "POST /upload?k=v HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        // 5. Incomplete Content-Length body
        "POST /inc HTTP/1.1\r\nHost: h\r\nContent-Length: 10\r\n\r\nabcde",
        // 6. HTTP/1.0 with Connection: keep-alive
        "GET /v10 HTTP/1.0\r\nConnection: keep-alive\r\n\r\n",
        // 7. HTTP/1.0 without keep-alive
        "GET /v10close HTTP/1.0\r\nHost: h\r\n\r\n",
    ];
    let payload = DetachedValue::Array(
        cases
            .iter()
            .map(|s| DetachedValue::Str((*s).to_string()))
            .collect(),
    );

    let check_results = |res: DetachedValue| {
        let DetachedValue::Array(rows) = res else {
            panic!("expected array result, got {res:?}");
        };
        assert_eq!(rows.len(), cases.len());
        for (idx, row) in rows.iter().enumerate() {
            let DetachedValue::Array(cols) = row else {
                panic!("expected row array");
            };
            assert_eq!(cols.len(), 4);
            assert_eq!(
                map_sorted(&cols[0]),
                map_sorted(&cols[1]),
                "stream parity mismatch on case {idx}"
            );
            assert_eq!(
                map_sorted(&cols[2]),
                map_sorted(&cols[3]),
                "request parity mismatch on case {idx}"
            );
        }

        // Spot-check key semantics.
        let r0 = match &rows[0] {
            DetachedValue::Array(c) => &c[0],
            _ => unreachable!(),
        };
        assert_eq!(map_get(r0, "complete"), Some(&DetachedValue::Imm(RED_TRUE)));
        assert_eq!(
            map_get(r0, "keep_alive"),
            Some(&DetachedValue::Imm(RED_TRUE))
        );
        assert_eq!(
            map_get(r0, "remainder"),
            Some(&DetachedValue::Str(String::new()))
        );
        let q0 = map_get(r0, "query").unwrap();
        assert_eq!(
            map_get(q0, "foo"),
            Some(&DetachedValue::Str("bar baz".to_string()))
        );
        assert_eq!(
            map_get(q0, "x"),
            Some(&DetachedValue::Str("/1".to_string()))
        );

        let r1 = match &rows[1] {
            DetachedValue::Array(c) => &c[0],
            _ => unreachable!(),
        };
        assert_eq!(
            map_get(r1, "complete"),
            Some(&DetachedValue::Imm(RED_FALSE))
        );
        assert_eq!(
            map_get(r1, "consumed"),
            Some(&DetachedValue::Imm(RedValue::from_int(0).0))
        );

        let r2 = match &rows[2] {
            DetachedValue::Array(c) => &c[0],
            _ => unreachable!(),
        };
        assert_eq!(
            map_get(r2, "remainder"),
            Some(&DetachedValue::Str(
                "GET /two HTTP/1.1\r\nHost: b\r\n\r\n".to_string()
            ))
        );

        let r3 = match &rows[3] {
            DetachedValue::Array(c) => &c[0],
            _ => unreachable!(),
        };
        assert_eq!(
            map_get(r3, "body"),
            Some(&DetachedValue::Str("hello world".to_string()))
        );
        assert_eq!(
            map_get(r3, "keep_alive"),
            Some(&DetachedValue::Imm(RED_FALSE))
        );

        let r5 = match &rows[5] {
            DetachedValue::Array(c) => &c[0],
            _ => unreachable!(),
        };
        assert_eq!(
            map_get(r5, "keep_alive"),
            Some(&DetachedValue::Imm(RED_TRUE))
        );
        let r6 = match &rows[6] {
            DetachedValue::Array(c) => &c[0],
            _ => unreachable!(),
        };
        assert_eq!(
            map_get(r6, "keep_alive"),
            Some(&DetachedValue::Imm(RED_FALSE))
        );
    };

    // Cold run.
    {
        let sys = ActorSystem::open(&slab, 128, 512 * 1024, 2, 5000).expect("open cold");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load cold");
        let res = run_ruby_main(&sys, &prog, payload.clone(), Duration::from_secs(5)).expect("run");
        check_results(res);
    }

    // Warm reload from persisted red.dust.
    {
        let sys = ActorSystem::open(&slab, 128, 512 * 1024, 2, 5000).expect("open warm");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load warm");
        let res = run_ruby_main(&sys, &prog, payload, Duration::from_secs(5)).expect("run warm");
        check_results(res);
    }
}
