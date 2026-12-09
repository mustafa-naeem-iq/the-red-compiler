use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use red_compiler::codegen::{
    allocate_registers, compile_aarch64_spilled, compile_host, compile_x86_64, VRegLoc,
};
use red_compiler::{CoatQuality, CodeKvEngine, IrBuilder, IrFunction, SlotKey, VmContext};

fn temp_slab_path(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "red_{name}_{nanos}_{}.red.dust",
        std::process::id()
    ))
}

fn build_hot_loop_fn() -> IrFunction {
    let mut b = IrBuilder::new();
    let limit = b.param(0);
    let _b = b.param(1);
    let acc = b.const_i64(0);
    let i = b.const_i64(0);
    let one = b.const_i64(1);

    let loop_hdr = b.new_label();
    let loop_body = b.new_label();
    let loop_exit = b.new_label();

    b.bind_label(loop_hdr);
    b.branch_lt(i, limit, loop_body, loop_exit);

    b.bind_label(loop_body);
    let next_acc = b.add(acc, i);
    b.mov(acc, next_acc);
    let next_i = b.add(i, one);
    b.mov(i, next_i);
    b.jump(loop_hdr);

    b.bind_label(loop_exit);
    b.ret(acc);
    b.build().unwrap()
}

fn build_18_vreg_pressure_fn(callee_slot: u32, helper_idx: u16) -> IrFunction {
    let mut b = IrBuilder::new();
    let a = b.param(0);
    let y = b.param(1);
    // Tag guard on `a` (requires even tag in low bit for fast path).
    b.guard_tag_eq(a, 1, 0);

    // Hot loop so loop VRegs win registers cleanly.
    let two = b.const_i64(2);
    let one = b.const_i64(1);
    let iter_limit = b.const_i64(4);
    let acc = b.const_i64(0);
    let idx = b.const_i64(0);
    let hdr = b.new_label();
    let body = b.new_label();
    let exit = b.new_label();
    b.bind_label(hdr);
    b.branch_lt(idx, iter_limit, body, exit);
    b.bind_label(body);
    let next_acc = b.add(acc, idx);
    b.mov(acc, next_acc);
    let next_idx = b.add(idx, one);
    b.mov(idx, next_idx);
    b.jump(hdr);
    b.bind_label(exit);

    // Push past 10 physical registers (18+ live / distinct VRegs) across calls.
    let v_call_slot = b.call_slot(callee_slot, a, y);
    let v_call_help = b.call_helper(helper_idx, a, two);
    let c1 = b.const_i64(3);
    let c2 = b.const_i64(5);
    let c3 = b.const_i64(7);
    let c4 = b.const_i64(11);
    let c5 = b.const_i64(13);
    let t1 = b.add(v_call_slot, v_call_help);
    let t2 = b.add(t1, acc);
    let t3 = b.add(t2, c1);
    let t4 = b.add(t3, c2);
    let t5 = b.add(t4, c3);
    let t6 = b.add(t5, c4);
    let out = b.add(t6, c5);
    b.ret(out);
    b.build().unwrap()
}

extern "C" fn helper_mul_add(_ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    a * b + 1
}

#[test]
fn test_regalloc_hot_loop_eliminates_spills_and_shrinks_code() {
    let func = build_hot_loop_fn();
    let aarch64_pool: &[u8] = &[19, 20, 21, 22, 23, 24, 25, 26, 27, 28];
    let plan = allocate_registers(&func, aarch64_pool);
    assert!(plan.saved_regs.len() <= 10);
    assert!(
        plan.locs.iter().all(|loc| matches!(loc, VRegLoc::Reg(_))),
        "all 7 VRegs in hot loop should fit in registers: {plan:?}"
    );

    let reg_code = compile_host(&func).expect("regalloc compile");
    let spilled_code = compile_aarch64_spilled(&func).expect("spilled baseline compile");
    assert!(
        reg_code.len() < spilled_code.len(),
        "expected regalloc blob ({}) to be smaller than spilled blob ({})",
        reg_code.len(),
        spilled_code.len()
    );

    let slab = temp_slab_path("hot_loop_regalloc");
    let mut engine = CodeKvEngine::open(&slab, 16, 64 * 1024).unwrap();
    engine
        .paint_ir(
            0,
            SlotKey::from_parts("test", b"hot_loop", 1),
            CoatQuality::Sealed,
            &[],
            &func,
        )
        .unwrap();
    let (res, hits) = engine.call(0, 1000, 0, -1);
    assert_eq!(res, 499_500);
    assert_eq!(hits, 0);
    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_regalloc_18_vregs_pressure_spills_safely_and_preserves_caller_regs_on_deopt() {
    let callee_fn = {
        let mut b = IrBuilder::new();
        let x = b.param(0);
        let y = b.param(1);
        let sum = b.add(x, y);
        b.ret(sum);
        b.build().unwrap()
    };
    let caller_fn = build_18_vreg_pressure_fn(1, 0);
    assert!(caller_fn.num_vregs >= 18);

    let aarch64_pool: &[u8] = &[19, 20, 21, 22, 23, 24, 25, 26, 27, 28];
    let plan = allocate_registers(&caller_fn, aarch64_pool);
    assert_eq!(plan.saved_regs.len(), 10);
    let spilled_count = plan
        .locs
        .iter()
        .filter(|loc| matches!(loc, VRegLoc::StackOffset(_)))
        .count();
    assert_eq!(spilled_count, caller_fn.num_vregs as usize - 10);

    let slab = temp_slab_path("pressure_regalloc");
    let mut engine = CodeKvEngine::open(&slab, 16, 64 * 1024).unwrap();
    engine.register_helper(0, helper_mul_add);
    engine
        .paint_ir(
            1,
            SlotKey::from_parts("test", b"callee", 1),
            CoatQuality::Sealed,
            &[],
            &callee_fn,
        )
        .unwrap();
    engine
        .paint_ir(
            0,
            SlotKey::from_parts("test", b"caller", 1),
            CoatQuality::Sealed,
            &[],
            &caller_fn,
        )
        .unwrap();

    // Fast path: a = 10 (even -> guard passes), y = 4
    // call_slot(10, 4) = 14
    // call_helper(10, 2) = 10*2 + 1 = 21
    // acc = 0 + 1 + 2 + 3 = 6
    // constants = 3 + 5 + 7 + 11 + 13 = 39
    // total = 14 + 21 + 6 + 39 = 80
    let (res, hits) = engine.call(0, 10, 4, -999);
    assert_eq!(res, 80);
    assert_eq!(hits, 0);

    // Deopt path: a = 11 (odd -> GuardTagEq fails, exercises deopt epilogue restoring callee-saved regs)
    let (deopt_res, deopt_hits) = engine.call(0, 11, 4, -999);
    assert_eq!(deopt_res, -999);
    assert_eq!(deopt_hits, 1);

    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_compaction_reclaims_superseded_and_invalidated_buckets_across_restart() {
    let slab = temp_slab_path("compact_restart");
    let fn_add = {
        let mut b = IrBuilder::new();
        let x = b.param(0);
        let y = b.param(1);
        let r = b.add(x, y);
        b.ret(r);
        b.build().unwrap()
    };
    let fn_sub = {
        let mut b = IrBuilder::new();
        let x = b.param(0);
        let y = b.param(1);
        let r = b.sub(x, y);
        b.ret(r);
        b.build().unwrap()
    };

    {
        let mut engine = CodeKvEngine::open(&slab, 32, 128 * 1024).unwrap();
        // Create 4 slots * 6 upgrades/rekeyings = 24 paints, then invalidate slot 3 -> 3 live slots.
        for slot in 0..4u32 {
            for round in 0..2u32 {
                let tag = format!("k_{slot}_{round}");
                let key = SlotKey::from_parts("test", tag.as_bytes(), round as u64);
                let f = if (slot + round) % 2 == 0 {
                    &fn_add
                } else {
                    &fn_sub
                };
                engine
                    .paint_ir(slot, key, CoatQuality::Primer, &[], f)
                    .unwrap();
                engine
                    .paint_ir(slot, key, CoatQuality::Polished, &[], f)
                    .unwrap();
                engine
                    .paint_ir(slot, key, CoatQuality::Sealed, &[], f)
                    .unwrap();
            }
        }
        engine.invalidate(3).unwrap();

        assert_eq!(engine.live_buckets(), 3);
        assert!(engine.superseded_buckets() > 0);

        let stats = engine.compact().expect("compact succeeded");
        assert_eq!(stats.live_buckets, 3);
        assert!(stats.reclaimed_buckets > 0);
        assert!(stats.slab_bytes_after < stats.slab_bytes_before);
        assert!(stats.arena_bytes_after < stats.arena_bytes_before);
        assert_eq!(engine.superseded_buckets(), 0);
        assert_eq!(engine.live_buckets(), 3);
    }

    // Reopen from compacted red.dust and verify all 3 live slots survive intact.
    let engine = CodeKvEngine::open(&slab, 32, 128 * 1024).unwrap();
    assert_eq!(engine.live_buckets(), 3);
    assert_eq!(engine.quality(0), CoatQuality::Sealed);
    assert_eq!(engine.quality(1), CoatQuality::Sealed);
    assert_eq!(engine.quality(2), CoatQuality::Sealed);
    assert_eq!(engine.quality(3), CoatQuality::Dry);

    // slot 0 round 1 -> (0+1)%2==1 -> sub(10, 3) = 7
    assert_eq!(engine.call(0, 10, 3, -1), (7, 0));
    // slot 1 round 1 -> (1+1)%2==0 -> add(10, 3) = 13
    assert_eq!(engine.call(1, 10, 3, -1), (13, 0));
    // slot 2 round 1 -> (2+1)%2==1 -> sub(10, 3) = 7
    assert_eq!(engine.call(2, 10, 3, -1), (7, 0));
    // slot 3 invalidated -> default fallback
    assert_eq!(engine.call(3, 10, 3, -1), (-1, 1));

    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_compaction_when_all_invalidated_leaves_16b_header_and_zero_arena() {
    let slab = temp_slab_path("compact_empty");
    let fn_add = {
        let mut b = IrBuilder::new();
        let x = b.param(0);
        let y = b.param(1);
        let r = b.add(x, y);
        b.ret(r);
        b.build().unwrap()
    };

    {
        let mut engine = CodeKvEngine::open(&slab, 16, 64 * 1024).unwrap();
        for slot in 0..3u32 {
            engine
                .paint_ir(
                    slot,
                    SlotKey::from_parts("test", &slot.to_le_bytes(), 1),
                    CoatQuality::Sealed,
                    &[],
                    &fn_add,
                )
                .unwrap();
        }
        for slot in 0..3u32 {
            engine.invalidate(slot).unwrap();
        }
        let stats = engine.compact().expect("compact empty slab");
        assert_eq!(stats.live_buckets, 0);
        assert!(stats.reclaimed_buckets >= 3);
        assert_eq!(stats.slab_bytes_after, 16);
        assert_eq!(stats.arena_bytes_after, 0);
    }

    let engine = CodeKvEngine::open(&slab, 16, 64 * 1024).unwrap();
    assert_eq!(engine.live_buckets(), 0);
    assert_eq!(engine.slab_file_len().unwrap(), 16);
    assert_eq!(engine.arena_used(), 0);
    assert_eq!(engine.call(0, 5, 6, -42), (-42, 1));

    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_x86_64_regalloc_plan_uses_five_callee_saved_and_spills_rest() {
    let func = build_18_vreg_pressure_fn(1, 0);
    let x86_pool: &[u8] = &[3, 12, 13, 14, 15];
    let plan = allocate_registers(&func, x86_pool);
    assert_eq!(plan.saved_regs.len(), 5);
    let spilled = plan
        .locs
        .iter()
        .filter(|loc| matches!(loc, VRegLoc::StackOffset(_)))
        .count();
    assert_eq!(spilled, func.num_vregs as usize - 5);
    assert_eq!(plan.frame_bytes % 16, 0);

    let machine_code = compile_x86_64(&func).expect("x86_64 compile");
    assert!(!machine_code.is_empty());
    assert!(machine_code.contains(&0xC3));
}

#[test]
fn test_large_frame_650_vregs_coalesce_and_native_exec() {
    // 1) Function with 650 simultaneously live VRegs (> 512 VRegs, frame > 4080 bytes).
    let mut b = IrBuilder::new();
    let base = b.param(0);
    let mut regs = Vec::with_capacity(650);
    for _ in 0..650 {
        regs.push(b.const_i64(1));
    }
    let mut acc = base;
    for r in regs {
        acc = b.add(acc, r);
    }
    b.ret(acc);
    let big = b.build().expect("valid >4080B IR function");
    assert!(
        big.frame_bytes() > 4080 && big.frame_bytes() <= red_compiler::ir::MAX_FRAME_BYTES,
        "unexpected frame_bytes={}",
        big.frame_bytes()
    );

    let coalesced = red_compiler::opt::coalesce_vregs(&big);
    assert!(
        coalesced.num_vregs >= 650,
        "expected >= 650 simultaneously live VRegs after coalesce, got {}",
        coalesced.num_vregs
    );
    assert!(coalesced.frame_bytes() > 4080);

    let slab = temp_slab_path("large_frame");
    let _ = std::fs::remove_file(&slab);
    let mut engine = CodeKvEngine::open(&slab, 16, 128 * 1024).unwrap();
    engine
        .paint_ir(
            0,
            SlotKey::from_parts("m18_large", b"big650", 1),
            CoatQuality::Sealed,
            &[],
            &big,
        )
        .expect("paint >4080B frame");
    assert_eq!(engine.call(0, 100, 0, 0), (750, 0));

    // 2) Sequential 700 non-overlapping temps must coalesce well below 512 VRegs.
    let mut b2 = IrBuilder::new();
    let mut running = b2.param(0);
    for i in 1..=700i64 {
        let c = b2.const_i64(i);
        running = b2.add(running, c);
    }
    b2.ret(running);
    let seq_fn = b2.build().unwrap();
    assert!(seq_fn.num_vregs > 700);
    let seq_coalesced = red_compiler::opt::coalesce_vregs(&seq_fn);
    assert!(
        seq_coalesced.num_vregs < 16,
        "expected sequential temps to coalesce < 16 VRegs, got {}",
        seq_coalesced.num_vregs
    );
    engine
        .paint_ir(
            1,
            SlotKey::from_parts("m18_large", b"seq700", 1),
            CoatQuality::Sealed,
            &[],
            &seq_fn,
        )
        .expect("paint seq700");
    assert_eq!(engine.call(1, 0, 0, 0), (700 * 701 / 2, 0));
    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_concurrent_multi_engine_warm_red_dust_reload() {
    let seed_slab = temp_slab_path("warm_seed");
    let _ = std::fs::remove_file(&seed_slab);
    let src = r#"
def helper_a(x)
  x * 3 + 1
end

def helper_b(x)
  helper_a(x) + 10
end

def main(state, msg)
  helper_b(msg)
end
"#;

    {
        let sys = red_compiler::ActorSystem::open(&seed_slab, 16, 128 * 1024, 2, 2000).unwrap();
        let cold = red_compiler::load_ruby_program(&sys, src, CoatQuality::Sealed).unwrap();
        assert_eq!(cold.cold_compiled, 3);
        assert_eq!(cold.warm_hits, 0);
    }
    let seed_bytes = std::fs::read(&seed_slab).expect("read seed red.dust");
    let _ = std::fs::remove_file(&seed_slab);

    let mut handles = Vec::new();
    for tid in 0..4usize {
        let bytes = seed_bytes.clone();
        handles.push(std::thread::spawn(move || {
            let p = temp_slab_path(&format!("warm_t{tid}"));
            std::fs::write(&p, &bytes).expect("write thread red.dust copy");
            let sys = red_compiler::ActorSystem::open(&p, 16, 128 * 1024, 2, 2000).unwrap();
            let warm = red_compiler::load_ruby_program(&sys, src, CoatQuality::Sealed).unwrap();
            assert_eq!(warm.cold_compiled, 0, "thread {tid} must not recompile");
            assert_eq!(warm.warm_hits, 3, "thread {tid} expected 3 warm hits");

            let out = red_compiler::run_ruby_main(
                &sys,
                &warm,
                red_compiler::DetachedValue::Imm(red_compiler::RedValue::from_int(7).0),
                std::time::Duration::from_secs(2),
            )
            .unwrap();
            assert_eq!(
                out,
                red_compiler::DetachedValue::Imm(red_compiler::RedValue::from_int(32).0)
            );
            let _ = std::fs::remove_file(&p);
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }
}
