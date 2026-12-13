use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use red_compiler::{
    intern_symbol, load_ruby_program, run_ruby_main, ActorId, ActorSystem, CoatQuality,
    DetachedValue, RedValue, RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m23_{}_{}_{}", name, std::process::id(), id));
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

fn dv_int(n: i64) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_int(n).0)
}

fn dv_sym(name: &str) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_symbol(intern_symbol(name)).0)
}

#[test]
fn test_selective_receive_filters_and_preserves_fifo_order() {
    let dir = TempDir::new("filter_fifo");
    let slab = dir.0.join("filter_fifo.red.dust");
    let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 2, 2000).expect("open");

    let src = r#"
def worker(state, msg)
  if state == nil
    reply_to = msg[1]
    a = receive(:a)
    b = receive(:b)
    return [:collected, reply_to, a[1], b[1]]
  end
  state.push(msg)
  if msg == "noise_2"
    reply_to = state[1]
    send(reply_to, [:done, state])
  end
  state
end

def main(state, msg)
  w = spawn(:worker, nil)
  send(w, [:start, self_pid])
  send_after(w, 10, "noise_1")
  send_after(w, 20, [:b, 20])
  send_after(w, 30, "noise_2")
  send_after(w, 40, [:a, 10])
  res = receive(:done)
  res[1]
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Polished).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array result, got {out:?}");
    };
    assert_eq!(items.len(), 6, "unexpected items: {items:?}");
    assert_eq!(items[0], dv_sym("collected"));
    assert_eq!(items[2], dv_int(10));
    assert_eq!(items[3], dv_int(20));
    assert_eq!(items[4], DetachedValue::Str("noise_1".to_string()));
    assert_eq!(items[5], DetachedValue::Str("noise_2".to_string()));
}

#[test]
fn test_selective_receive_straight_line_async_pipeline_and_non_blocking_workers() {
    let dir = TempDir::new("pipeline_1worker");
    let slab = dir.0.join("pipeline.red.dust");
    let db_path = dir.0.join("pipeline.sqlite");
    // Single scheduler worker thread: proves parked actors never block the worker thread.
    let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 1, 2000).expect("open");

    let src = r##"
def fast_peer(state, msg)
  if msg[0] == :ping
    send(msg[1], [:pong, msg[2] * 3])
  end
  state
end

def pipeline(state, msg)
  db_path = msg[0]
  reply_to = msg[1]
  db_id = nif_call("sqlite_open", [db_path])
  nif_call_async("sqlite_query", [db_id, "SELECT 40 + 2 AS ans;"], :db_done)
  db_reply = receive(:db_done)
  rows = db_reply[1]
  ans = rows[0]["ans"]
  nif_call("sqlite_close", [db_id])

  send_after(self_pid, 25, [:step2, ans + 57])
  s2 = receive(:step2)
  send(reply_to, [:pipe_done, s2[1]])
  s2[1]
end

def main(state, msg)
  pipe = spawn(:pipeline, nil)
  peer = spawn(:fast_peer, 0)
  send(pipe, [msg, self_pid])
  send(peer, [:ping, self_pid, 14])
  pong = receive(:pong)
  pipe_res = receive(:pipe_done)
  [pong[1], pipe_res[1]]
end
"##;

    let prog = load_ruby_program(&sys, src, CoatQuality::Polished).expect("load");
    let db_arg = DetachedValue::Str(db_path.to_string_lossy().into_owned());
    let out = run_ruby_main(&sys, &prog, db_arg, Duration::from_secs(5)).expect("run");

    assert_eq!(out, DetachedValue::Array(vec![dv_int(42), dv_int(99)]));
}

#[test]
fn test_selective_receive_while_loop_rescue_closure_and_gc_survival() {
    let dir = TempDir::new("loop_rescue_gc");
    let slab = dir.0.join("loop_rescue_gc.red.dust");
    let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 2, 2000).expect("open");

    let src = r#"
def worker(state, msg)
  reply_to = msg
  acc = 0
  rescued = 0
  inc = ->(n) { acc += n }
  i = 0
  while i < 3
    # Allocate enough objects to force Cheney GC across suspend/resume.
    garbage = []
    j = 0
    while j < 40
      garbage.push("tmp_" + j.to_s)
      j += 1
    end
    begin
      item = receive(:item)
      inc.call(item[1])
      if item[2]
        raise "post_resume_err"
      end
    rescue => e
      if e == "post_resume_err"
        rescued += 1
      end
    end
    i += 1
  end
  send(reply_to, [:loop_done, acc, rescued, garbage.length])
  [acc, rescued]
end

def main(state, msg)
  w = spawn(:worker, nil)
  send(w, self_pid)
  send_after(w, 5, [:item, 10, false])
  send_after(w, 15, [:item, 25, true])
  send_after(w, 25, [:item, 7, false])
  res = receive(:loop_done)
  [res[1], res[2], res[3]]
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Polished).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    assert_eq!(
        out,
        DetachedValue::Array(vec![dv_int(42), dv_int(1), dv_int(40)])
    );
    assert!(
        sys.metrics().gc_collections > 0,
        "expected GC collections to run during coroutine suspend/resume"
    );
}

#[test]
fn test_selective_receive_timeout_zero_stale_timer_and_warm_reload() {
    let dir = TempDir::new("timeout_warm");
    let slab = dir.0.join("timeout_warm.red.dust");

    let src = r#"
def main(state, msg)
  r_zero = receive(:missing, 0)
  r_to = receive(:never, 35)

  send_after(self_pid, 10, [:early, 777])
  r_early = receive(:early, 60)

  # Wait longer than the 60ms timer above: stale timeout for wait_seq must be ignored!
  send_after(self_pid, 85, :probe_after_stale)
  r_probe = receive()

  [r_zero, r_to, r_early[1], r_probe]
end
"#;

    {
        let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 2, 2000).expect("open cold");
        let prog = load_ruby_program(&sys, src, CoatQuality::Polished).expect("load cold");
        assert!(prog.cold_compiled > 0);
        assert_eq!(prog.warm_hits, 0);

        let started = Instant::now();
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(5),
        )
        .expect("run cold");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(100),
            "expected timeout + probe timers to wait naturally, took {elapsed:?}"
        );

        assert_eq!(
            out,
            DetachedValue::Array(vec![
                DetachedValue::Imm(RED_NIL),
                DetachedValue::Imm(RED_NIL),
                dv_int(777),
                dv_sym("probe_after_stale"),
            ])
        );
    }

    {
        let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 2, 2000).expect("open warm");
        let prog = load_ruby_program(&sys, src, CoatQuality::Polished).expect("load warm");
        assert_eq!(prog.cold_compiled, 0, "expected full red.dust warm hit");
        assert!(prog.warm_hits > 0);

        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(5),
        )
        .expect("run warm");
        assert_eq!(
            out,
            DetachedValue::Array(vec![
                DetachedValue::Imm(RED_NIL),
                DetachedValue::Imm(RED_NIL),
                dv_int(777),
                dv_sym("probe_after_stale"),
            ])
        );
    }

    // Verify synchronous calls to coroutine functions fail fast at compile time.
    let err_sys =
        ActorSystem::open(dir.0.join("err.red.dust"), 64, 1024 * 1024, 1, 2000).expect("open err");
    let bad_src = r#"
def waiter
  receive(:x)
end

def main(state, msg)
  waiter()
end
"#;
    let err = load_ruby_program(&err_sys, bad_src, CoatQuality::Polished)
        .expect_err("sync call to coroutine must error")
        .to_string();
    assert!(err.contains("coroutine"), "unexpected error message: {err}");

    let _unused: Option<ActorId> = None;
}
