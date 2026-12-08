use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use red_compiler::codegen::compile_host;
use red_compiler::opt::{
    hoist_loop_invariants, optimize_for_coat, propagate_copies_and_dedup_guards,
};
use red_compiler::{CoatQuality, CodeKvEngine, Inst, IrBuilder, PaintOutcome, SlotKey};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_opt_{}_{}_{}.red.dust",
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

const fn tag_fixnum(n: i64) -> i64 {
    (n << 1) | 1
}

#[test]
fn opt_constant_folding_identities_and_dce_shrink_ir_and_preserve_semantics() {
    let mut b = IrBuilder::new();
    let p0 = b.param(0);
    let zero = b.const_i64(0);
    let one = b.const_i64(1);
    let ten = b.const_i64(10);

    // Dead code: never used in return.
    let dead1 = b.mul(p0, ten);
    let _dead2 = b.add(dead1, one);

    // Identity chain: (p0 + 0) * 1 => p0
    let id1 = b.add(p0, zero);
    let id2 = b.mul(id1, one);

    // Constant fold: (10 << 1) | 1 => 21
    let c_shl = b.shl_imm(ten, 1);
    let c_tag = b.bit_or(c_shl, one);
    let res = b.add(id2, c_tag);
    b.ret(res);
    let raw = b.build().expect("raw");

    let opt = optimize_for_coat(1, &raw, CoatQuality::Polished, &BTreeMap::new()).expect("opt");
    assert!(opt.func.insts.len() < raw.insts.len());
    assert!(!opt.func.insts.iter().any(|i| matches!(
        i,
        Inst::Mul { .. } | Inst::ShlImm { .. } | Inst::BitOr { .. }
    )));

    let tmp = TempSlab::new("fold_dce");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let k = SlotKey::from_parts("ruby:4.0:Opt#fold", b"fold", 1);
    assert_eq!(
        engine
            .paint_tiered(1, k, CoatQuality::Polished, &raw)
            .expect("paint_tiered"),
        PaintOutcome::Painted(CoatQuality::Polished)
    );
    assert_eq!(engine.call(1, 100, 0, -1), (121, 0));
}

#[test]
fn opt_redundant_guard_elimination_strips_duplicate_fixnum_checks() {
    let mut b = IrBuilder::new();
    let pa = b.param(0);
    let pb = b.param(1);
    b.guard_tag_eq(pa, 1, 1);
    b.guard_tag_eq(pa, 1, 1);
    let copy_a = b.new_vreg();
    b.mov(copy_a, pa);
    b.guard_tag_eq(copy_a, 1, 1);
    b.guard_eq(pa, pb);
    b.guard_eq(pb, copy_a);
    let sum = b.add(pa, pb);
    b.ret(sum);
    let raw = b.build().expect("raw");

    let deduped = propagate_copies_and_dedup_guards(&raw);
    let tag_guards = deduped
        .insts
        .iter()
        .filter(|i| matches!(i, Inst::GuardTagEq { .. }))
        .count();
    let eq_guards = deduped
        .insts
        .iter()
        .filter(|i| matches!(i, Inst::GuardEq { .. }))
        .count();
    assert_eq!(tag_guards, 1);
    assert_eq!(eq_guards, 1);

    let tmp = TempSlab::new("dedup_guards");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let k = SlotKey::from_parts("ruby:4.0:Opt#guard", b"guard", 1);
    engine
        .paint_tiered(1, k, CoatQuality::Polished, &raw)
        .expect("paint");

    assert_eq!(
        engine.call(1, tag_fixnum(5), tag_fixnum(5), -999),
        (tag_fixnum(5) * 2, 0)
    );
    assert_eq!(engine.call(1, 4, 4, -999), (-999, 1));
    assert_eq!(
        engine.call(1, tag_fixnum(5), tag_fixnum(6), -999),
        (-999, 1)
    );
}

#[test]
fn opt_licm_hoists_loop_invariant_guards_and_unboxing_out_of_hot_loop() {
    let mut b = IrBuilder::new();
    let n = b.param(0);
    let step = b.param(1);
    let acc = b.const_i64(0);
    let i = b.const_i64(0);
    let one = b.const_i64(1);

    let l_head = b.new_label();
    let l_body = b.new_label();
    let l_exit = b.new_label();

    b.bind_label(l_head);
    b.branch_lt(i, n, l_body, l_exit);

    b.bind_label(l_body);
    b.guard_tag_eq(step, 1, 1);
    let unboxed_step = b.sar_imm(step, 1);
    let next_acc = b.add(acc, unboxed_step);
    b.mov(acc, next_acc);
    let next_i = b.add(i, one);
    b.mov(i, next_i);
    b.jump(l_head);

    b.bind_label(l_exit);
    b.ret(acc);
    let raw = b.build().expect("raw");

    let hoisted = hoist_loop_invariants(&raw);
    let head_pos = hoisted
        .insts
        .iter()
        .position(|inst| *inst == Inst::Label(l_head))
        .expect("head label");
    let backedge_pos = hoisted
        .insts
        .iter()
        .position(|inst| *inst == Inst::Jump { target: l_head })
        .expect("backedge");

    let loop_body = &hoisted.insts[head_pos..backedge_pos];
    assert!(!loop_body
        .iter()
        .any(|inst| matches!(inst, Inst::GuardTagEq { .. } | Inst::SarImm { .. })));

    let tmp = TempSlab::new("licm");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let k = SlotKey::from_parts("ruby:4.0:Opt#licm", b"licm", 1);
    engine
        .paint_tiered(1, k, CoatQuality::Sealed, &raw)
        .expect("paint sealed");

    // 100 * 3 = 300, 0 interp hits.
    assert_eq!(engine.call(1, 100, tag_fixnum(3), -777), (300, 0));
    // Non-Fixnum step deopts immediately (even when n=0? Wait: with hoisted guard, n=5 triggers guard!).
    assert_eq!(engine.call(1, 5, 0x1000, -777), (-777, 1));
}

#[test]
fn opt_sealed_cross_slot_inlining_eliminates_call_and_wires_reverse_invalidation() {
    let mut b_callee = IrBuilder::new();
    let ca = b_callee.param(0);
    let cb = b_callee.param(1);
    b_callee.guard_tag_eq(ca, 1, 1);
    b_callee.guard_tag_eq(cb, 1, 1);
    let ua = b_callee.sar_imm(ca, 1);
    let ub = b_callee.sar_imm(cb, 1);
    let prod = b_callee.mul(ua, ub);
    let shl = b_callee.shl_imm(prod, 1);
    let one = b_callee.const_i64(1);
    let res = b_callee.bit_or(shl, one);
    b_callee.ret(res);
    let callee_ir = b_callee.build().expect("callee");

    let mut b_caller = IrBuilder::new();
    let a = b_caller.param(0);
    let b = b_caller.param(1);
    b_caller.guard_tag_eq(a, 1, 1);
    b_caller.guard_tag_eq(b, 1, 1);
    let sub = b_caller.call_slot(1, a, b);
    let two = b_caller.const_i64(2);
    let out = b_caller.add(sub, two); // tag(n) + 2 == tag(n + 1)
    b_caller.ret(out);
    let caller_ir = b_caller.build().expect("caller");

    let mut known = BTreeMap::new();
    known.insert(1, callee_ir.clone());
    let opt = optimize_for_coat(2, &caller_ir, CoatQuality::Sealed, &known).expect("opt sealed");
    assert_eq!(opt.inlined_deps, vec![1]);
    assert!(!opt
        .func
        .insts
        .iter()
        .any(|inst| matches!(inst, Inst::CallSlot { .. })));
    let tag_guards = opt
        .func
        .insts
        .iter()
        .filter(|inst| matches!(inst, Inst::GuardTagEq { .. }))
        .count();
    assert_eq!(tag_guards, 2);

    let tmp = TempSlab::new("inline_cascade");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let k1 = SlotKey::from_parts("ruby:4.0:Callee#mul", b"c", 1);
    let k2 = SlotKey::from_parts("ruby:4.0:Caller#main", b"m", 1);

    engine
        .paint_tiered(1, k1, CoatQuality::Sealed, &callee_ir)
        .expect("paint 1");
    engine
        .paint_tiered(2, k2, CoatQuality::Sealed, &caller_ir)
        .expect("paint 2");

    // (6 * 7) + 1 = 43 => tag(43) = 87
    assert_eq!(
        engine.call(2, tag_fixnum(6), tag_fixnum(7), -555),
        (tag_fixnum(43), 0)
    );

    // Invalidating callee slot 1 must cascade to caller slot 2 automatically.
    let invalidated = engine.invalidate(1).expect("invalidate 1");
    assert_eq!(invalidated, vec![1, 2]);
    assert_eq!(engine.quality(1), CoatQuality::Dry);
    assert_eq!(engine.quality(2), CoatQuality::Dry);
    assert_eq!(
        engine.call(2, tag_fixnum(6), tag_fixnum(7), -555),
        (-555, 1)
    );
}

#[test]
fn opt_paint_tiered_monotonic_progression_shrinks_native_code_from_primer_to_sealed() {
    let mut b = IrBuilder::new();
    let p0 = b.param(0);
    let p1 = b.param(1);
    b.guard_tag_eq(p0, 1, 1);
    b.guard_tag_eq(p0, 1, 1);
    let zero = b.const_i64(0);
    let one = b.const_i64(1);
    let d1 = b.mul(p0, p1);
    let _d2 = b.sub(d1, one);
    let x = b.add(p0, zero);
    let y = b.mul(x, one);
    let sum = b.add(y, p1);
    b.ret(sum);
    let raw = b.build().expect("raw");

    let primer_bytes = compile_host(&raw).expect("primer bytes");
    let sealed_ir =
        optimize_for_coat(7, &raw, CoatQuality::Sealed, &BTreeMap::new()).expect("sealed ir");
    let sealed_bytes = compile_host(&sealed_ir.func).expect("sealed bytes");
    assert!(sealed_bytes.len() < primer_bytes.len());

    let tmp = TempSlab::new("tiered_prog");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let k = SlotKey::from_parts("ruby:4.0:Prog#fn", b"p", 1);

    assert_eq!(
        engine
            .paint_tiered(7, k, CoatQuality::Primer, &raw)
            .expect("primer"),
        PaintOutcome::Painted(CoatQuality::Primer)
    );
    assert_eq!(
        engine
            .paint_tiered(7, k, CoatQuality::Polished, &raw)
            .expect("polished"),
        PaintOutcome::Painted(CoatQuality::Polished)
    );
    assert_eq!(
        engine
            .paint_tiered(7, k, CoatQuality::Sealed, &raw)
            .expect("sealed"),
        PaintOutcome::Painted(CoatQuality::Sealed)
    );
    assert_eq!(
        engine
            .paint_tiered(7, k, CoatQuality::Sealed, &raw)
            .expect("skip sealed"),
        PaintOutcome::SkippedAlreadySealed
    );
    assert_eq!(engine.call(7, 11, 22, -1), (33, 0));
}
