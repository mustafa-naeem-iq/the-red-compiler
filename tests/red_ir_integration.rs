use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use red_compiler::codegen::{compile_aarch64, compile_x86_64};
use red_compiler::{
    CoatQuality, CodeKvEngine, Inst, IrBuilder, IrError, IrFunction, LabelId, PaintOutcome,
    SlotKey, VReg, VmContext,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_ir_{}_{}_{}.red.dust",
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

unsafe extern "C" fn helper_add_ten(_ctx: *mut VmContext, a: i64, _b: i64) -> i64 {
    a.wrapping_add(10)
}

#[test]
fn ir_ruby_tagged_fixnum_fast_path_and_deopt_on_non_fixnum() {
    let tmp = TempSlab::new("fixnum_guard");
    let mut engine = CodeKvEngine::open(&tmp.0, 64, 64 * 1024).expect("open");

    // Computes Ruby Fixnum: (a + 2*b) with tag guards on a and b.
    let mut b = IrBuilder::new();
    let pa = b.param(0);
    let pb = b.param(1);
    b.guard_tag_eq(pa, 1, 1);
    b.guard_tag_eq(pb, 1, 1);
    let ua = b.sar_imm(pa, 1);
    let ub = b.sar_imm(pb, 1);
    let two_b = b.shl_imm(ub, 1);
    let sum = b.add(ua, two_b);
    let shifted = b.shl_imm(sum, 1);
    let one = b.const_i64(1);
    let tagged = b.bit_or(shifted, one);
    b.ret(tagged);
    let ir = b.build().expect("valid ir");

    let key = SlotKey::from_parts("ruby:4.0:Calc#f", b"fixnum_v1", 1);
    assert_eq!(
        engine
            .paint_ir(1, key, CoatQuality::Sealed, &[], &ir)
            .expect("paint_ir"),
        PaintOutcome::Painted(CoatQuality::Sealed)
    );

    // tag(10)=21, tag(-3)=-5 => 10 + 2*(-3) = 4 => tag(4) = 9, 0 interp hits.
    assert_eq!(
        engine.call(1, tag_fixnum(10), tag_fixnum(-3), -999),
        (tag_fixnum(4), 0)
    );

    // Passing non-Fixnum heap pointer (even value) must trigger GuardTagEq deopt.
    assert_eq!(engine.call(1, 0x7F88_0010, tag_fixnum(1), -999), (-999, 1));
    assert_eq!(engine.call(1, tag_fixnum(1), 0x7F88_0010, -888), (-888, 1));
}

#[test]
fn ir_native_loop_sum_persists_across_red_dust_restart() {
    let tmp = TempSlab::new("loop_sum");
    let key = SlotKey::from_parts("ruby:4.0:Loop#sum", b"loop_v1", 1);

    {
        let mut engine = CodeKvEngine::open(&tmp.0, 64, 64 * 1024).expect("open 1");
        let mut b = IrBuilder::new();
        let n = b.param(0);
        let acc = b.const_i64(0);
        let i = b.const_i64(0);
        let one = b.const_i64(1);

        let l_head = b.new_label();
        let l_body = b.new_label();
        let l_exit = b.new_label();

        b.bind_label(l_head);
        b.branch_lt(i, n, l_body, l_exit);

        b.bind_label(l_body);
        let next_acc = b.add(acc, i);
        b.mov(acc, next_acc);
        let next_i = b.add(i, one);
        b.mov(i, next_i);
        b.jump(l_head);

        b.bind_label(l_exit);
        b.ret(acc);
        let ir = b.build().expect("valid loop ir");

        engine
            .paint_ir(4, key, CoatQuality::Sealed, &[], &ir)
            .expect("paint loop");
        assert_eq!(engine.call(4, 1000, 0, -1), (499_500, 0));
    }

    let reopened = CodeKvEngine::open(&tmp.0, 64, 64 * 1024).expect("reopen");
    assert_eq!(reopened.quality(4), CoatQuality::Sealed);
    assert_eq!(reopened.call(4, 1000, 0, -1), (499_500, 0));
}

#[test]
fn ir_cross_slot_call_and_helper_with_live_invalidation() {
    let tmp = TempSlab::new("cross_slot");
    let mut engine = CodeKvEngine::open(&tmp.0, 64, 64 * 1024).expect("open");
    engine.register_helper(0, helper_add_ten);

    // Slot 1: a * b
    let mut b1 = IrBuilder::new();
    let p0 = b1.param(0);
    let p1 = b1.param(1);
    let mul = b1.mul(p0, p1);
    b1.ret(mul);
    let ir1 = b1.build().expect("ir1");

    // Slot 2: CallSlot(1, a, b) -> CallHelper(0, res, 0) => (a * b) + 10
    let mut b2 = IrBuilder::new();
    let c0 = b2.param(0);
    let c1 = b2.param(1);
    let sub_res = b2.call_slot(1, c0, c1);
    let final_res = b2.call_helper(0, sub_res, c1);
    b2.ret(final_res);
    let ir2 = b2.build().expect("ir2");

    let k1 = SlotKey::from_parts("ruby:4.0:A#mul", b"mul", 1);
    let k2 = SlotKey::from_parts("ruby:4.0:B#wrap", b"wrap", 1);
    engine
        .paint_ir(1, k1, CoatQuality::Sealed, &[], &ir1)
        .expect("paint 1");
    engine
        .paint_ir(2, k2, CoatQuality::Sealed, &[], &ir2)
        .expect("paint 2");

    // 6 * 7 + 10 = 52, 0 interp hits.
    assert_eq!(engine.call(2, 6, 7, 100), (52, 0));

    // Invalidate slot 1 ONLY (slot 2 calls slot 1 dynamically, not inlined).
    // Calling slot 2 triggers slot 1's interpreter trampoline returning fallback_value=100 -> 100 + 10 = 110 with 1 interp hit!
    let inv = engine.invalidate(1).expect("invalidate 1");
    assert_eq!(inv, vec![1]);
    assert_eq!(engine.call(2, 6, 7, 100), (110, 1));
}

#[test]
fn ir_validation_and_both_arch_backends() {
    let bad_vreg = IrFunction {
        num_vregs: 1,
        num_labels: 0,
        insts: vec![Inst::Ret { src: VReg(99) }],
    };
    assert_eq!(bad_vreg.validate(), Err(IrError::InvalidVReg(VReg(99))));

    let bad_label = IrFunction {
        num_vregs: 1,
        num_labels: 1,
        insts: vec![Inst::Jump { target: LabelId(0) }],
    };
    assert_eq!(bad_label.validate(), Err(IrError::UnboundLabel(LabelId(0))));

    let bad_shift = IrFunction {
        num_vregs: 1,
        num_labels: 0,
        insts: vec![Inst::ShlImm {
            dst: VReg(0),
            src: VReg(0),
            shift: 64,
        }],
    };
    assert_eq!(bad_shift.validate(), Err(IrError::InvalidShift(64)));

    let mut b = IrBuilder::new();
    let a = b.param(0);
    let c = b.param(1);
    b.guard_eq(a, c);
    let sum = b.add(a, c);
    b.ret(sum);
    let valid = b.build().expect("valid");

    assert!(!compile_aarch64(&valid).expect("aarch64").is_empty());
    assert!(!compile_x86_64(&valid).expect("x86_64").is_empty());
}
