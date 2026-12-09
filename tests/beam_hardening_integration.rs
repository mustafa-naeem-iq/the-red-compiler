use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorId, ActorStatus, ActorSystem, CoatQuality,
    DetachedValue, ExitReason, NifKind, RedValue, RestartStrategy, RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m17_{}_{}_{}", name, std::process::id(), id));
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

#[test]
fn test_bounded_mailbox_backpressure_drops_and_counts() {
    let dir = TempDir::new("mailbox_cap");
    let slab = dir.0.join("mailbox.red.dust");
    let sys = ActorSystem::open(&slab, 16, 128 * 1024, 1, 1000).expect("open");

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_c = Arc::clone(&gate);
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let entered_c = Arc::clone(&entered);

    sys.register_nif(
        "block_until_released",
        NifKind::Fast,
        Arc::new(move |_| {
            {
                let (m, cv) = &*entered_c;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            let (m, cv) = &*gate_c;
            let mut g = m.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
            Ok(DetachedValue::Imm(RED_NIL))
        }),
    );

    let src = r#"
def busy_actor(state, msg)
  if msg == :hold
    nif_call("block_until_released", [])
    return state
  end
  state + msg
end

def main(state, msg)
  0
end
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let busy_slot = prog
        .slot_names
        .iter()
        .position(|n| n == "busy_actor")
        .expect("busy_actor slot") as u32;

    let pid = sys.spawn(busy_slot, RedValue::from_int(0).0);
    assert!(sys.set_max_mailbox(pid, 4));

    // Trigger turn 1 which blocks inside the gate NIF.
    let hold_sym = DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("hold")).0);
    assert!(sys.send_detached(ActorId(0), pid, hold_sym));
    {
        let (m, cv) = &*entered;
        let mut started = m.lock().unwrap();
        while !*started {
            started = cv.wait(started).unwrap();
        }
    }

    // Mailbox capacity is 4: first 4 queued messages succeed, remaining 6 drop.
    let mut accepted = 0usize;
    let mut dropped = 0usize;
    for i in 1..=10i64 {
        if sys.send(ActorId(0), pid, RedValue::from_int(i).0) {
            accepted += 1;
        } else {
            dropped += 1;
        }
    }
    assert_eq!(accepted, 4);
    assert_eq!(dropped, 6);
    assert_eq!(sys.metrics().mailbox_drops, 6);

    // Release gate and confirm the 4 accepted messages process cleanly (1+2+3+4 = 10).
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_detached_state(pid),
        Some(DetachedValue::Imm(RedValue::from_int(10).0))
    );
}

#[test]
fn test_bidirectional_link_crash_propagation_and_trap_exit() {
    let dir = TempDir::new("links");
    let slab = dir.0.join("links.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let src = r#"
def doomed_worker(state, msg)
  if msg == :boom
    raise "linked_boom"
  end
  state
end

def linked_no_trap(state, msg)
  if state.nil?
    w = spawn(:doomed_worker, 0)
    link(w)
    return w
  end
  state
end

def trap_supervisor(state, msg)
  if state.nil?
    trap_exit(true)
    w = spawn(:doomed_worker, 0)
    link(w)
    return { worker: w, exits: [] }
  end
  exits = state[:exits]
  exits << msg
  state[:exits] = exits
  state
end

def main(state, msg)
  p1 = spawn(:linked_no_trap, nil)
  send(p1, :init)
  p2 = spawn(:trap_supervisor, nil)
  send(p2, :init)
  [p1, p2]
end
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run");

    let DetachedValue::Array(pids) = out else {
        panic!("expected pids array, got {out:?}");
    };
    let p1 = ActorId(match pids[0] {
        DetachedValue::Imm(r) => RedValue(r).as_pid().unwrap(),
        _ => panic!("expected pid"),
    });
    let p2 = ActorId(match pids[1] {
        DetachedValue::Imm(r) => RedValue(r).as_pid().unwrap(),
        _ => panic!("expected pid"),
    });

    let DetachedValue::Imm(w1_raw) = sys.actor_detached_state(p1).expect("p1 state") else {
        panic!("expected w1 pid");
    };
    let w1 = ActorId(RedValue(w1_raw).as_pid().unwrap());

    let DetachedValue::Map(m2) = sys.actor_detached_state(p2).expect("p2 state") else {
        panic!("expected p2 map");
    };
    let w2_sym = DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("worker")).0);
    let w2 = m2
        .iter()
        .find(|(k, _)| *k == w2_sym)
        .and_then(|(_, v)| match v {
            DetachedValue::Imm(r) => RedValue(*r).as_pid(),
            _ => None,
        })
        .map(ActorId)
        .expect("w2 pid");

    let boom = DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("boom")).0);
    assert!(sys.send_detached(ActorId(0), w1, boom.clone()));
    assert!(sys.send_detached(ActorId(0), w2, boom));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    // p1 did not trap exits, so crashing w1 killed p1 too.
    assert_eq!(
        sys.actor_status(p1),
        Some(ActorStatus::Dead(ExitReason::Killed))
    );

    // p2 trapped exits, so p2 remained alive and received ["EXIT", w2_pid, -20].
    assert_eq!(sys.actor_status(p2), Some(ActorStatus::Waiting));
    let DetachedValue::Map(m2_after) = sys.actor_detached_state(p2).expect("p2 after") else {
        panic!("expected p2 map after");
    };
    let exits_sym =
        DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("exits")).0);
    let exits = m2_after
        .iter()
        .find(|(k, _)| *k == exits_sym)
        .map(|(_, v)| v.clone())
        .expect("exits entry");
    assert_eq!(
        exits,
        DetachedValue::Array(vec![DetachedValue::Array(vec![
            DetachedValue::Str("EXIT".into()),
            DetachedValue::Imm(RedValue::from_pid(w2.0).0),
            DetachedValue::Imm(RedValue::from_int(-20).0),
        ])])
    );
}

#[test]
fn test_supervisor_rest_for_one_restarts_only_downstream_children() {
    let dir = TempDir::new("rest_for_one");
    let slab = dir.0.join("rfo.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let src = r#"
def worker_fn(state, msg)
  if msg == :crash_now
    crash(-3)
  end
  state + msg
end
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let slot = prog
        .slot_names
        .iter()
        .position(|n| n == "worker_fn")
        .expect("slot") as u32;

    let (_, pids) = sys.spawn_supervisor_group(
        RestartStrategy::RestForOne,
        &[
            (slot, RedValue::from_int(100).0),
            (slot, RedValue::from_int(200).0),
            (slot, RedValue::from_int(300).0),
        ],
        2,
    );
    let (a, b, c) = (pids[0], pids[1], pids[2]);

    assert!(sys.send(ActorId(0), a, RedValue::from_int(1).0));
    assert!(sys.send(ActorId(0), b, RedValue::from_int(2).0));
    assert!(sys.send(ActorId(0), c, RedValue::from_int(3).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    assert_eq!(sys.actor_state(a), Some(RedValue::from_int(101).0));
    assert_eq!(sys.actor_state(b), Some(RedValue::from_int(202).0));
    assert_eq!(sys.actor_state(c), Some(RedValue::from_int(303).0));

    // Crash B -> RestForOne must leave A untouched (101) and reset B (200) and C (300).
    let crash_sym =
        DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("crash_now")).0);
    assert!(sys.send_detached(ActorId(0), b, crash_sym));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    assert_eq!(sys.metrics().supervisor_restarts, 1);
    assert_eq!(sys.actor_state(a), Some(RedValue::from_int(101).0));
    assert_eq!(sys.actor_state(b), Some(RedValue::from_int(200).0));
    assert_eq!(sys.actor_state(c), Some(RedValue::from_int(300).0));
}

#[test]
fn test_http_keep_alive_10_requests_and_crypto_nist_rfc4231_vectors() {
    let dir = TempDir::new("keepalive_crypto");
    let slab = dir.0.join("ka.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let src = r#"
def on_conn(state, msg)
  if msg.nil?
    tcp_close(state)
    return 0
  end
  req = http_parse_request(msg)
  step = req["query"]["i"]
  body = "{\"ok\":true,\"i\":\"" + step + "\"}"
  conn_hdr = if req["keep_alive"]
    "keep-alive"
  else
    "close"
  end
  resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: " + body.length.to_s + "\r\nConnection: " + conn_hdr + "\r\n\r\n" + body
  tcp_write(state, resp)
  if !req["keep_alive"]
    tcp_close(state)
  end
  state
end

def main(state, msg)
  s0 = nif_call("crypto_sha256", [""])
  s1 = nif_call("crypto_sha256", ["abc"])
  h1 = nif_call("crypto_hmac_sha256", ["Jefe", "what do ya want for nothing?"])
  r1 = nif_call("crypto_random_hex", [16])
  r2 = nif_call("crypto_random_hex", [16])

  sock = tcp_listen(0, :on_conn)
  port = tcp_local_port(sock)
  [s0, s1, h1, r1, r2, port]
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(3),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(
        items[0],
        DetachedValue::Str(
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()
        )
    );
    assert_eq!(
        items[1],
        DetachedValue::Str(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()
        )
    );
    assert_eq!(
        items[2],
        DetachedValue::Str(
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843".into()
        )
    );
    let DetachedValue::Str(r1) = &items[3] else {
        panic!("expected hex str");
    };
    let DetachedValue::Str(r2) = &items[4] else {
        panic!("expected hex str");
    };
    assert_eq!(r1.len(), 32);
    assert_eq!(r2.len(), 32);
    assert!(r1.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(r1, r2);

    let DetachedValue::Imm(port_raw) = items[5] else {
        panic!("expected port int");
    };
    let port = RedValue(port_raw).as_int().expect("port") as u16;
    let addr = format!("127.0.0.1:{port}");

    // Reuse one single TcpStream for 10 sequential Keep-Alive HTTP/1.1 requests.
    let mut stream = TcpStream::connect(&addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 512];

    for i in 0..10 {
        let conn = if i == 9 { "close" } else { "keep-alive" };
        let req =
            format!("GET /ping?i={i} HTTP/1.1\r\nHost: localhost\r\nConnection: {conn}\r\n\r\n");
        stream.write_all(req.as_bytes()).expect("write");

        loop {
            if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr_str = std::str::from_utf8(&buf[..hdr_end]).expect("utf8 hdr");
                let clen = hdr_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.eq_ignore_ascii_case("Content-Length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .expect("Content-Length");
                let total = hdr_end + 4 + clen;
                if buf.len() >= total {
                    let body = std::str::from_utf8(&buf[hdr_end + 4..total]).unwrap();
                    assert_eq!(body, format!("{{\"ok\":true,\"i\":\"{i}\"}}"));
                    buf.drain(..total);
                    break;
                }
            }
            let n = stream.read(&mut tmp).expect("read");
            assert!(n > 0, "unexpected EOF on request {i}");
            buf.extend_from_slice(&tmp[..n]);
        }
    }
}
