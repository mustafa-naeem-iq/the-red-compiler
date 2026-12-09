use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorId, ActorSystem, CoatQuality, DetachedValue, RedValue,
    RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_ruby_fe_{}_{}_{}.red.dust",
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
fn test_ruby_compute_loops_and_truthiness() {
    let tmp = TempSlab::new("compute");
    let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 2, 1000).expect("open");

    let src = r#"
def fib(n)
  if n < 2
    return n
  end
  a = 0
  b = 1
  i = 2
  while i <= n
    tmp = a + b
    a = b
    b = tmp
    i += 1
  end
  b
end

def main(state, msg)
  zero_truthy = if 0
    10
  else
    999
  end
  false_falsy = if false || nil
    999
  else
    5
  end
  and_val = (1 > 0 && 20 / 4 == 5 && 17 % 5 == 2 && 4 * 4 == 16 && 10 - 3 == 7 && 0 + 15 == 15)
  neg = -3
  if and_val
    fib(10) + zero_truthy + false_falsy + neg
  else
    -1
  end
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    assert_eq!(prog.cold_compiled, 2);
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run");
    // fib(10)=55 + 10 + 5 - 3 = 67
    assert_eq!(out, DetachedValue::Imm(RedValue::from_int(67).0));
}

#[test]
fn test_ruby_oop_class_ivars_arrays_hashes_strings() {
    let tmp = TempSlab::new("oop");
    let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 2, 1000).expect("open");

    let src = r#"
class Order
  def initialize(id)
    @id = id
    @items = []
    @meta = {"currency" => "USD", "open" => true}
    @total = 0
  end

  def add_price(price)
    @items.push(price)
    @total += price
    self
  end

  def set_tag(tag)
    @meta["tag"] = tag
    self
  end

  def summary
    "Order#" + @id.to_s + ":" + @items.length.to_s + ":" + @total.to_s + ":" + @meta["currency"] + ":" + @meta["tag"]
  end
end

def main(state, msg)
  o = Order.new(77)
  o.add_price(15)
  o.add_price(25)
  o.set_tag("vip")
  o.summary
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
    assert_eq!(out, DetachedValue::Str("Order#77:2:40:USD:vip".to_string()));
}

#[test]
fn test_ruby_multi_actor_ping_pong_and_timer() {
    let tmp = TempSlab::new("actors_timer");
    let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 2, 1000).expect("open");
    sys.enable_output_capture(true);

    let src = include_str!("../examples/actor_ping_pong.rb").to_string()
        + r#"
def timer_sink(state, msg)
  puts("timer_got:" + msg)
  msg
end

def kick_timer(state, msg)
  sink = spawn(:timer_sink, nil)
  send_after(sink, 25, "delayed-pong")
  sink
end
"#;

    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let main_out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run main");
    assert_eq!(
        main_out,
        DetachedValue::Str("order#42 count=2 ack".to_string())
    );

    // Trigger kick_timer slot
    let kick_slot = prog
        .slot_names
        .iter()
        .position(|n| n == "kick_timer")
        .expect("kick_timer slot") as u32;
    let kicker = sys.spawn(kick_slot, RED_NIL);
    assert!(sys.send(ActorId(0), kicker, RED_NIL));

    let t0 = Instant::now();
    while sys.io_metrics().timers_fired < 1 && t0.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(sys.wait_idle(Duration::from_secs(2)));

    let lines = sys.take_captured_output();
    assert!(
        lines.iter().any(|l| l == "received: order#42 count=2 ack"),
        "missing ping-pong line in {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l == "timer_got:delayed-pong"),
        "missing timer line in {lines:?}"
    );
}

#[test]
fn test_ruby_live_http_server_on_kqueue() {
    let tmp = TempSlab::new("ruby_http");
    let sys = ActorSystem::open(&tmp.0, 32, 256 * 1024, 4, 2000).expect("open");

    let src = r#"
def on_conn(sock_id, req)
  if req.nil?
    tcp_close(sock_id)
    return sock_id
  end

  if req.include?("/health")
    body = "{\"ok\":true}"
  else
    body = "hello-ruby-actor"
  end

  resp = "HTTP/1.1 200 OK\r\nContent-Length: " + body.length.to_s + "\r\n\r\n" + body
  tcp_write(sock_id, resp)
  tcp_close(sock_id)
  sock_id
end

def main(state, msg)
  sock = tcp_listen(0, :on_conn)
  tcp_local_port(sock)
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let port_val = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run");
    let DetachedValue::Imm(raw_port) = port_val else {
        panic!("expected fixnum port, got {port_val:?}");
    };
    let port = RedValue(raw_port).as_int().expect("port int") as u16;
    assert!(port > 0);
    let addr = format!("127.0.0.1:{port}");

    let mut handles = Vec::with_capacity(20);
    for i in 0..20 {
        let addr_cloned = addr.clone();
        handles.push(thread::spawn(move || {
            let mut stream = TcpStream::connect(&addr_cloned).expect("connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("timeout");
            let is_health = i % 2 == 0;
            let req = if is_health {
                b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n".as_slice()
            } else {
                b"GET /hello HTTP/1.1\r\nHost: localhost\r\n\r\n".as_slice()
            };
            stream.write_all(req).expect("write");
            let mut resp = String::new();
            stream.read_to_string(&mut resp).expect("read");
            if is_health {
                assert!(resp.ends_with("{\"ok\":true}"), "bad health resp: {resp}");
            } else {
                assert!(resp.ends_with("hello-ruby-actor"), "bad hello resp: {resp}");
            }
        }));
    }

    for h in handles {
        h.join().expect("http client thread");
    }

    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.io_metrics().tcp_accepts, 20);
}

#[test]
fn test_ruby_cold_to_warm_red_dust_reload() {
    let tmp = TempSlab::new("cold_warm");
    let src = r#"
def square(x)
  x * x
end

def main(state, msg)
  square(9) + square(4)
end
"#;

    let expected = DetachedValue::Imm(RedValue::from_int(97).0);

    {
        let sys1 = ActorSystem::open(&tmp.0, 32, 256 * 1024, 2, 1000).expect("open sys1");
        let p1 = load_ruby_program(&sys1, src, CoatQuality::Sealed).expect("load sys1");
        assert_eq!(p1.cold_compiled, 2);
        assert_eq!(p1.warm_hits, 0);
        let res1 = run_ruby_main(
            &sys1,
            &p1,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(2),
        )
        .expect("run sys1");
        assert_eq!(res1, expected);
    }

    {
        let sys2 = ActorSystem::open(&tmp.0, 32, 256 * 1024, 2, 1000).expect("open sys2");
        let p2 = load_ruby_program(&sys2, src, CoatQuality::Sealed).expect("load sys2");
        assert_eq!(p2.cold_compiled, 0);
        assert_eq!(p2.warm_hits, 2);
        let res2 = run_ruby_main(
            &sys2,
            &p2,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(2),
        )
        .expect("run sys2");
        assert_eq!(res2, expected);
    }
}
