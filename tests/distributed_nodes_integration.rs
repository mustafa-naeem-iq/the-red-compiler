use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use red_compiler::{
    intern_symbol, load_ruby_program, run_ruby_main, ActorId, ActorStatus, ActorSystem,
    CoatQuality, DetachedValue, ExitReason, NodeConfig, RedValue, RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m24_{}_{}_{}", name, std::process::id(), id));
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

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn gen_self_signed_cert(dir: &TempDir) -> (String, String) {
    let cert_path = dir.0.join("cluster_cert.pem");
    let key_path = dir.0.join("cluster_key.pem");
    let out = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key_path.to_str().unwrap(),
            "-out",
            cert_path.to_str().unwrap(),
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
        ])
        .output()
        .expect("invoke openssl req");
    assert!(
        out.status.success(),
        "openssl req failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        cert_path.to_string_lossy().into_owned(),
        key_path.to_string_lossy().into_owned(),
    )
}

fn dv_int(n: i64) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_int(n).0)
}

fn dv_sym(name: &str) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_symbol(intern_symbol(name)).0)
}

#[test]
fn test_tls_cookie_handshake_rejects_bad_cookie_and_accepts_valid_peers() {
    let dir = TempDir::new("cookie_tls");
    let (cert, key) = gen_self_signed_cert(&dir);

    let sys_a =
        ActorSystem::open(dir.0.join("a.red.dust"), 64, 512 * 1024, 2, 2000).expect("open a");
    let sys_b =
        ActorSystem::open(dir.0.join("b.red.dust"), 64, 512 * 1024, 2, 2000).expect("open b");
    let sys_rogue =
        ActorSystem::open(dir.0.join("rogue.red.dust"), 64, 512 * 1024, 2, 2000).expect("open r");

    let addr_a = sys_a
        .start_node(NodeConfig::new(
            "node_a",
            "super-secret-cookie",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start a");
    let addr_b = sys_b
        .start_node(NodeConfig::new(
            "node_b",
            "super-secret-cookie",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start b");
    let _addr_r = sys_rogue
        .start_node(NodeConfig::new(
            "node_rogue",
            "wrong-cookie",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start rogue");

    let err = sys_rogue
        .connect_node(&addr_b.to_string())
        .expect_err("wrong cookie must be rejected over TLS");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(sys_rogue.connected_nodes().is_empty());

    let peer_name = sys_a
        .connect_node(&addr_b.to_string())
        .expect("valid cookie must succeed");
    assert_eq!(peer_name, "node_b");
    assert_eq!(sys_a.node_name().as_deref(), Some("node_a"));
    assert_eq!(sys_a.connected_nodes(), vec!["node_b".to_string()]);

    let deadline = Instant::now() + Duration::from_secs(2);
    while sys_b.connected_nodes().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(sys_b.connected_nodes(), vec!["node_a".to_string()]);
    assert!(sys_a.connect_node(&addr_a.to_string()).is_err());
}

#[test]
fn test_cross_node_whereis_send_reply_and_selective_receive_in_ruby() {
    let dir = TempDir::new("ruby_rpc");
    let (cert, key) = gen_self_signed_cert(&dir);

    let sys_b =
        ActorSystem::open(dir.0.join("b.red.dust"), 64, 512 * 1024, 2, 2000).expect("open b");
    let addr_b = sys_b
        .start_node(NodeConfig::new(
            "calc_node",
            "cluster-cookie-42",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start b");

    let src_b = r#"
def calc_worker(state, msg)
  if msg[0] == :add
    reply_to = msg[1]
    a = msg[2]
    b = msg[3]
    meta = msg[4]
    send(reply_to, [:ans, a + b, meta["lang"], meta[:tag], self_pid, node_self])
    return state + 1
  end
  state
end

def main(state, msg)
  w = spawn(:calc_worker, 0)
  register(:calc, w)
  w
end
"#;
    let prog_b = load_ruby_program(&sys_b, src_b, CoatQuality::Polished).expect("load b");
    let _worker_pid = run_ruby_main(
        &sys_b,
        &prog_b,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(3),
    )
    .expect("run b");

    let sys_a =
        ActorSystem::open(dir.0.join("a.red.dust"), 64, 512 * 1024, 2, 2000).expect("open a");
    let _addr_a = sys_a
        .start_node(NodeConfig::new(
            "api_node",
            "cluster-cookie-42",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start a");

    let src_a = r##"
def main(state, msg)
  peer = node_connect("__PEER_ADDR__")
  remote = whereis_remote(peer, :calc)
  send(remote, [:add, self_pid, 20, 22, { "lang" => "ruby", :tag => :dist_ok }])
  reply = receive(:ans, 3000)
  [node_self, peer, nodes.length, reply[1], reply[2], reply[3], reply[5]]
end
"##
    .replace("__PEER_ADDR__", &addr_b.to_string());

    let prog_a = load_ruby_program(&sys_a, &src_a, CoatQuality::Polished).expect("load a");
    let out = run_ruby_main(
        &sys_a,
        &prog_a,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run a");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Str("api_node".to_string()),
            DetachedValue::Str("calc_node".to_string()),
            dv_int(1),
            dv_int(42),
            DetachedValue::Str("ruby".to_string()),
            dv_sym("dist_ok"),
            DetachedValue::Str("calc_node".to_string()),
        ])
    );
}

#[test]
fn test_remote_monitor_and_link_crash_propagation_over_tls() {
    let dir = TempDir::new("remote_faults");
    let (cert, key) = gen_self_signed_cert(&dir);

    let sys_b =
        ActorSystem::open(dir.0.join("b.red.dust"), 64, 512 * 1024, 2, 2000).expect("open b");
    let addr_b = sys_b
        .start_node(NodeConfig::new(
            "fault_b",
            "fault-cookie",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start b");

    let src_b = r#"
def doomed(state, msg)
  if msg == :boom
    crash(-7)
  end
  state
end

def main(state, msg)
  w = spawn(:doomed, 0)
  register(:doomed, w)
  w
end
"#;
    let prog_b = load_ruby_program(&sys_b, src_b, CoatQuality::Polished).expect("load b");
    let _ = run_ruby_main(
        &sys_b,
        &prog_b,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(3),
    )
    .expect("run b");

    let sys_a =
        ActorSystem::open(dir.0.join("a.red.dust"), 64, 512 * 1024, 2, 2000).expect("open a");
    let _addr_a = sys_a
        .start_node(NodeConfig::new(
            "fault_a",
            "fault-cookie",
            "127.0.0.1:0",
            &cert,
            &key,
        ))
        .expect("start a");
    let peer = sys_a.connect_node(&addr_b.to_string()).expect("connect");
    assert_eq!(peer, "fault_b");

    // Non-trapping linked actor on node A should be killed cleanly when remote doomed actor crashes.
    let src_a = r##"
def unguarded(state, msg)
  link(msg)
  state
end

def observer(state, msg)
  remote = whereis_remote("fault_b", :doomed)
  vict = spawn(:unguarded, 0)
  send(vict, remote)

  monitor(remote)
  trap_exit(true)
  link(remote)

  # Give unguarded a turn to register link before triggering remote crash.
  send_after(remote, 30, :boom)

  down_msg = receive("DOWN", 3000)
  exit_msg = receive("EXIT", 3000)
  [down_msg[0], down_msg[1] == remote, down_msg[2], exit_msg[0], exit_msg[1] == remote, exit_msg[2], vict]
end
"##;

    let prog_a = load_ruby_program(&sys_a, src_a, CoatQuality::Polished).expect("load a");
    let obs_slot = prog_a
        .slot_names
        .iter()
        .position(|n| n == "observer")
        .expect("observer slot") as u32;
    let obs_pid = sys_a.spawn(obs_slot, RED_NIL);
    assert!(sys_a.send(ActorId(0), obs_pid, RED_NIL));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(st) = sys_a.actor_detached_state(obs_pid) {
            if st != DetachedValue::Imm(RED_NIL) {
                let DetachedValue::Array(items) = st else {
                    panic!("expected array state, got {st:?}");
                };
                assert_eq!(items[0], DetachedValue::Str("DOWN".to_string()));
                assert_eq!(items[1], DetachedValue::Imm(red_compiler::RED_TRUE));
                assert_eq!(items[2], dv_int(-7));
                assert_eq!(items[3], DetachedValue::Str("EXIT".to_string()));
                assert_eq!(items[4], DetachedValue::Imm(red_compiler::RED_TRUE));
                assert_eq!(items[5], dv_int(-7));
                let DetachedValue::Imm(vict_raw) = items[6] else {
                    panic!("expected victim pid");
                };
                let vict_pid = ActorId(RedValue(vict_raw).as_pid().expect("pid tag"));
                let k_deadline = Instant::now() + Duration::from_secs(2);
                while sys_a.actor_status(vict_pid) != Some(ActorStatus::Dead(ExitReason::Killed))
                    && Instant::now() < k_deadline
                {
                    thread::sleep(Duration::from_millis(10));
                }
                assert_eq!(
                    sys_a.actor_status(vict_pid),
                    Some(ActorStatus::Dead(ExitReason::Killed))
                );
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fault signals"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn test_netsplit_disconnect_and_cli_two_process_tls_cluster() {
    let dir = TempDir::new("netsplit_cli");
    let (cert, key) = gen_self_signed_cert(&dir);

    // Part A: Netsplit disconnect triggers DOWN and EXIT with reason -11 (NoConnection).
    {
        let sys_b =
            ActorSystem::open(dir.0.join("nb.red.dust"), 64, 512 * 1024, 2, 2000).expect("open nb");
        let addr_b = sys_b
            .start_node(NodeConfig::new(
                "split_b",
                "split-cookie",
                "127.0.0.1:0",
                &cert,
                &key,
            ))
            .expect("start nb");
        let src_b = r#"
def steady(state, msg)
  state
end
def main(state, msg)
  w = spawn(:steady, 0)
  register(:steady, w)
  w
end
"#;
        let prog_b = load_ruby_program(&sys_b, src_b, CoatQuality::Polished).expect("load nb");
        let _ = run_ruby_main(
            &sys_b,
            &prog_b,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(3),
        )
        .expect("run nb");

        let sys_a =
            ActorSystem::open(dir.0.join("na.red.dust"), 64, 512 * 1024, 2, 2000).expect("open na");
        let _ = sys_a
            .start_node(NodeConfig::new(
                "split_a",
                "split-cookie",
                "127.0.0.1:0",
                &cert,
                &key,
            ))
            .expect("start na");
        assert_eq!(sys_a.connect_node(&addr_b.to_string()).unwrap(), "split_b");

        let src_a = r#"
def main(state, msg)
  remote = whereis_remote("split_b", :steady)
  monitor(remote)
  trap_exit(true)
  link(remote)
  down_msg = receive("DOWN", 3000)
  exit_msg = receive("EXIT", 3000)
  [down_msg[2], exit_msg[2]]
end
"#;
        let prog_a = load_ruby_program(&sys_a, src_a, CoatQuality::Polished).expect("load na");
        let watcher = sys_a.spawn(prog_a.entry_slot, RED_NIL);
        assert!(sys_a.send(ActorId(0), watcher, RED_NIL));

        // Give watcher a moment to send MONITOR_REQ + LINK_REQ before simulating netsplit.
        thread::sleep(Duration::from_millis(60));
        drop(sys_b);

        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(st) = sys_a.actor_detached_state(watcher) {
                if st != DetachedValue::Imm(RED_NIL) {
                    assert_eq!(st, DetachedValue::Array(vec![dv_int(-11), dv_int(-11)]));
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for netsplit signals"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    // Part B: Two separate `red` OS processes communicating over TLS with cookie auth.
    let red_bin = env!("CARGO_BIN_EXE_red");
    let port_b = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        l.local_addr().unwrap().port()
    };
    let port_a = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port a");
        l.local_addr().unwrap().port()
    };
    let addr_b = format!("127.0.0.1:{port_b}");
    let addr_a = format!("127.0.0.1:{port_a}");

    let node_b_rb = dir.0.join("cli_node_b.rb");
    let node_a_rb = dir.0.join("cli_node_a.rb");
    std::fs::write(
        &node_b_rb,
        r#"
def echo_service(state, msg)
  if msg[0] == :ping
    send(msg[1], [:pong, msg[2] + " from " + node_self])
  end
  state
end

def main(state, msg)
  w = spawn(:echo_service, nil)
  register(:echo_srv, w)
  0
end
"#,
    )
    .expect("write cli_node_b.rb");

    std::fs::write(
        &node_a_rb,
        r#"
def main(state, msg)
  srv = whereis_remote("cli_b", :echo_srv)
  send(srv, [:ping, self_pid, "hello"])
  reply = receive(:pong, 3000)
  node_self + ":" + reply[1]
end
"#,
    )
    .expect("write cli_node_a.rb");

    let mut child_b = Command::new(red_bin)
        .args([
            "run",
            "--slab",
            dir.0.join("cli_b.red.dust").to_str().unwrap(),
            "--node",
            "cli_b",
            "--cookie",
            "cli-cluster-secret",
            "--node-listen",
            &addr_b,
            "--node-cert",
            &cert,
            "--node-key",
            &key,
            "--serve",
            node_b_rb.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cli_b");
    let stderr_b = child_b.stderr.take().expect("stderr_b");
    let _guard_b = ChildGuard(Some(child_b));

    let mut ready = false;
    let mut reader_b = BufReader::new(stderr_b);
    let mut line = String::new();
    while reader_b.read_line(&mut line).unwrap_or(0) > 0 {
        if line.contains("[red serve] reactor running") {
            ready = true;
            break;
        }
        line.clear();
    }
    assert!(ready, "cli_b did not report serve readiness");
    thread::spawn(move || {
        let mut sink = String::new();
        while reader_b.read_line(&mut sink).unwrap_or(0) > 0 {
            sink.clear();
        }
    });

    let out_a = Command::new(red_bin)
        .args([
            "run",
            "--slab",
            dir.0.join("cli_a.red.dust").to_str().unwrap(),
            "--node",
            "cli_a",
            "--cookie",
            "cli-cluster-secret",
            "--node-listen",
            &addr_a,
            "--node-cert",
            &cert,
            "--node-key",
            &key,
            "--connect",
            &addr_b,
            node_a_rb.to_str().unwrap(),
        ])
        .output()
        .expect("run cli_a");

    assert!(
        out_a.status.success(),
        "cli_a failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out_a.stdout),
        String::from_utf8_lossy(&out_a.stderr)
    );
    let stdout = String::from_utf8_lossy(&out_a.stdout);
    let stderr_a = String::from_utf8_lossy(&out_a.stderr);
    assert_eq!(
        stdout.trim(),
        "cli_a:hello from cli_b",
        "cli_a stderr={stderr_a}"
    );
}
