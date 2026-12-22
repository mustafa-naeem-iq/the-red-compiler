use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use red_compiler::{
    intern_symbol, load_ruby_program, run_ruby_main, ActorId, ActorSystem, CoatQuality,
    DetachedValue, RedValue, ACTOR_ABORT_SENTINEL, RED_NIL,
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

#[test]
fn test_sealed_bare_receive_in_while_loop_stdout_cold_and_warm() {
    let dir = TempDir::new("sealed_while_bare_recv");
    let script = dir.0.join("repro.rb");
    let slab = dir.0.join("repro.red.dust");
    let src = r#"
def worker(state, msg)
  reply_to = msg
  send_after(reply_to, 10, 10)
  send_after(reply_to, 20, 20)
  send_after(reply_to, 30, 30)
  nil
end

def main(state, msg)
  w = spawn(:worker, nil)
  send(w, self_pid)
  got = 0
  sum = 0
  while got < 3
    reply = receive()
    got = got + 1
    sum = sum + reply
    puts(got.to_s + " " + sum.to_s)
  end
  [got, sum]
end
"#;
    std::fs::write(&script, src).expect("write script");

    let red_bin = env!("CARGO_BIN_EXE_red");
    for (run_idx, expect_warm) in [(0, false), (1, true)] {
        let output = Command::new(red_bin)
            .args([
                "run",
                "--slab",
                slab.to_str().expect("slab utf8"),
                script.to_str().expect("script utf8"),
            ])
            .output()
            .expect("spawn red binary");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "run {run_idx} failed: status={} stdout={stdout:?} stderr={stderr:?}",
            output.status
        );
        assert!(
            !stdout.contains("Object") && !stdout.contains("Numeric"),
            "run {run_idx} corrupted stdout: {stdout:?}"
        );
        assert!(
            !stdout.contains(&ACTOR_ABORT_SENTINEL.to_string()),
            "run {run_idx} hit ACTOR_ABORT_SENTINEL: {stdout:?}"
        );
        assert_eq!(stdout, "1 10\n2 30\n3 60\n[3, 60]\n", "run {run_idx} stdout");
        if expect_warm {
            assert!(
                stderr.contains("cold=0 warm=2"),
                "expected warm reload on run {run_idx}, got stderr={stderr:?}"
            );
        } else {
            assert!(
                stderr.contains("cold=2 warm=0"),
                "expected cold compile on run {run_idx}, got stderr={stderr:?}"
            );
        }
    }
}

#[test]
fn test_sealed_while_receive_tag_timeout_strings_gc_cold_and_warm() {
    let dir = TempDir::new("sealed_tag_timeout_gc");
    let slab = dir.0.join("sealed_tag_timeout_gc.red.dust");
    let src = r#"
def worker(state, msg)
  reply_to = msg
  got = 0
  sum = 0
  timeouts = 0
  log = ""
  while got < 3
    garbage = []
    k = 0
    while k < 48
      garbage.push("gc_" + k.to_s)
      k = k + 1
    end
    item = receive(:tick, 25)
    if item == nil
      timeouts = timeouts + 1
      log = log + "T:"
    else
      val = item[1]
      got = got + 1
      sum = sum + val
      log = log + got.to_s + "=" + sum.to_s + ";"
    end
  end
  send(reply_to, [:done, got, sum, timeouts, log, garbage.length])
  [got, sum]
end

def main(state, msg)
  w = spawn(:worker, nil)
  send(w, self_pid)
  send_after(w, 10, [:tick, 10])
  # Leave a gap > 25ms so receive(:tick, 25) times out and resumes cleanly.
  send_after(w, 60, [:tick, 20])
  send_after(w, 80, [:tick, 30])
  res = receive(:done)
  [res[1], res[2], res[3], res[4], res[5]]
end
"#;

    for expect_warm in [false, true] {
        let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 2, 2000).expect("open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load sealed");
        if expect_warm {
            assert_eq!(prog.cold_compiled, 0, "expected warm reload");
            assert!(prog.warm_hits > 0);
        } else {
            assert!(prog.cold_compiled > 0, "expected cold compile");
            assert_eq!(prog.warm_hits, 0);
        }
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(5),
        )
        .expect("run sealed");
        let DetachedValue::Array(items) = out else {
            panic!("expected array result, got {out:?}");
        };
        assert_eq!(items.len(), 5, "unexpected result: {items:?}");
        assert_eq!(items[0], dv_int(3));
        assert_eq!(items[1], dv_int(60));
        let DetachedValue::Imm(to_raw) = items[2] else {
            panic!("expected int timeout count, got {:?}", items[2]);
        };
        let to_count = RedValue(to_raw).as_int().expect("timeout fixnum");
        assert!(to_count >= 1, "expected at least 1 timeout, got {to_count}");
        let DetachedValue::Str(log) = &items[3] else {
            panic!("expected string log, got {:?}", items[3]);
        };
        assert!(
            log.contains("1=10;") && log.contains("2=30;") && log.contains("3=60;"),
            "unexpected log: {log:?}"
        );
        assert!(
            log.contains("T:"),
            "expected timeout marker in log: {log:?}"
        );
        assert_eq!(items[4], dv_int(48));
        assert!(
            sys.metrics().gc_collections > 0,
            "expected GC collections during Sealed coroutine suspend/resume"
        );
    }
}

#[test]
fn test_sealed_nested_reducible_inner_while_inside_receive_outer_while() {
    let dir = TempDir::new("sealed_nested_loops");
    let slab = dir.0.join("sealed_nested_loops.red.dust");
    let src = r#"
def producer(state, msg)
  reply_to = msg
  send_after(reply_to, 10, 2)
  send_after(reply_to, 20, 4)
  send_after(reply_to, 30, 6)
  nil
end

def main(state, msg)
  p = spawn(:producer, nil)
  send(p, self_pid)
  got = 0
  total = 0
  label = ""
  while got < 3
    v = receive()
    inner_sum = 0
    j = 0
    while j < 5
      inner_sum = inner_sum + (v * 2) + 1
      j = j + 1
    end
    got = got + 1
    total = total + inner_sum
    label = label + got.to_s + ":" + inner_sum.to_s + ";"
  end
  [got, total, label]
end
"#;

    // v=2 -> 5*(4+1)=25; v=4 -> 5*(8+1)=45; v=6 -> 5*(12+1)=65; total = 135
    let expected = DetachedValue::Array(vec![
        dv_int(3),
        dv_int(135),
        DetachedValue::Str("1:25;2:45;3:65;".to_string()),
    ]);

    for expect_warm in [false, true] {
        let sys = ActorSystem::open(&slab, 64, 1024 * 1024, 2, 2000).expect("open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load sealed");
        if expect_warm {
            assert_eq!(prog.cold_compiled, 0, "expected warm reload");
            assert!(prog.warm_hits > 0);
        } else {
            assert!(prog.cold_compiled > 0, "expected cold compile");
            assert_eq!(prog.warm_hits, 0);
        }
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(5),
        )
        .expect("run sealed");
        assert_eq!(out, expected);
    }
}
