use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use red_compiler::yarv::{int2fix, RUBY_QUNDEF};
use red_compiler::{
    compile_yarv_for_slot, compile_yarv_to_ir, parse_yarv_text, CoatQuality, CodeKvEngine, Inst,
    SlotKey, YarvError,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_yarv_{}_{}_{}.red.dust",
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
fn yarv_fixnum_arithmetic_and_bignum_overflow_deopt() {
    // Ruby: def calc(a, b); (a + b * 2) - 3; end
    let yarv = "\
HEADER 2 2
GETLOCAL 4
GETLOCAL 3
PUTFIX 2
OPT_MULT
OPT_PLUS
PUTFIX 3
OPT_MINUS
LEAVE
";
    let iseq = parse_yarv_text(yarv).expect("parse yarv");
    let ir = compile_yarv_to_ir(&iseq).expect("compile ir");

    let tmp = TempSlab::new("arith_deopt");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let key = SlotKey::from_parts("ruby:4.0:Demo#calc", yarv.as_bytes(), 1);
    engine
        .paint_tiered(1, key, CoatQuality::Sealed, &ir)
        .expect("paint");

    // 10 + (-3 * 2) - 3 = 1
    assert_eq!(
        engine.call(1, int2fix(10), int2fix(-3), RUBY_QUNDEF),
        (int2fix(1), 0)
    );

    // Non-Fixnum heap pointer deopts cleanly.
    assert_eq!(
        engine.call(1, 0x7F88_0010, int2fix(1), RUBY_QUNDEF),
        (RUBY_QUNDEF, 1)
    );

    // 63-bit signed Fixnum overflow: ((1 << 61) + (1 << 61)) overflows Fixnum -> deopts!
    let huge = int2fix(1i64 << 61);
    assert_eq!(
        engine.call(1, huge, int2fix(1i64 << 60), RUBY_QUNDEF),
        (RUBY_QUNDEF, 1)
    );
}

#[test]
fn yarv_cruby_bottom_tested_while_loop_with_sealed_licm() {
    // Exact CRuby 4.0.6 layout for:
    // def loop_sum(n, step); acc = 0; i = 0; while i < n; acc += step; i += 1; end; acc; end
    let yarv = "\
HEADER 4 2
PUTFIX 0
SETLOCAL 4
PUTFIX 0
SETLOCAL 3
JUMP 27
PUTNIL
POP
JUMP 27
LABEL 12
GETLOCAL 4
GETLOCAL 5
OPT_PLUS
SETLOCAL 4
GETLOCAL 3
PUTFIX 1
OPT_PLUS
SETLOCAL 3
LABEL 27
GETLOCAL 3
GETLOCAL 6
OPT_LT
BRANCHIF 12
PUTNIL
POP
GETLOCAL 4
LEAVE
";
    let iseq = parse_yarv_text(yarv).expect("parse loop");
    let ir = compile_yarv_to_ir(&iseq).expect("compile loop");

    let tmp = TempSlab::new("while_licm");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let key = SlotKey::from_parts("ruby:4.0:Demo#loop_sum", yarv.as_bytes(), 1);
    engine
        .paint_tiered(1, key, CoatQuality::Sealed, &ir)
        .expect("paint sealed");

    // 1000 * 3 = 3000
    assert_eq!(
        engine.call(1, int2fix(1000), int2fix(3), RUBY_QUNDEF),
        (int2fix(3000), 0)
    );
    // Non-Fixnum `step` triggers hoisted guard deopt on entry.
    assert_eq!(
        engine.call(1, int2fix(5), 0x7F00_1000, RUBY_QUNDEF),
        (RUBY_QUNDEF, 1)
    );
}

#[test]
fn yarv_if_elsif_else_expression_stack_merge() {
    // Ruby: if a == b then a + 10 elsif a < b then b - a else a * b end
    let yarv = "\
HEADER 2 2
GETLOCAL 4
GETLOCAL 3
OPT_EQ
BRANCHUNLESS 15
GETLOCAL 4
PUTFIX 10
OPT_PLUS
LEAVE
LABEL 15
GETLOCAL 4
GETLOCAL 3
OPT_LT
BRANCHUNLESS 30
GETLOCAL 3
GETLOCAL 4
OPT_MINUS
LEAVE
LABEL 30
GETLOCAL 4
GETLOCAL 3
OPT_MULT
LEAVE
";
    let iseq = parse_yarv_text(yarv).expect("parse branch");
    let ir = compile_yarv_to_ir(&iseq).expect("compile branch");

    let tmp = TempSlab::new("branch_merge");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let key = SlotKey::from_parts("ruby:4.0:Demo#branch", yarv.as_bytes(), 1);
    engine
        .paint_tiered(1, key, CoatQuality::Sealed, &ir)
        .expect("paint");

    assert_eq!(
        engine.call(1, int2fix(5), int2fix(5), RUBY_QUNDEF),
        (int2fix(15), 0)
    );
    assert_eq!(
        engine.call(1, int2fix(3), int2fix(10), RUBY_QUNDEF),
        (int2fix(7), 0)
    );
    assert_eq!(
        engine.call(1, int2fix(8), int2fix(4), RUBY_QUNDEF),
        (int2fix(32), 0)
    );
}

#[test]
fn yarv_cross_method_send_self_slot_inlining_and_qundef_deopt_propagation() {
    let callee_yarv = "\
HEADER 2 2
GETLOCAL 4
GETLOCAL 3
OPT_MULT
LEAVE
";
    let caller_yarv = "\
HEADER 2 2
PUTSELF
GETLOCAL 4
GETLOCAL 3
SEND_SELF_SLOT 1 2
PUTFIX 1
OPT_PLUS
LEAVE
";
    let callee_ir = compile_yarv_to_ir(&parse_yarv_text(callee_yarv).unwrap()).unwrap();
    let caller_ir = compile_yarv_to_ir(&parse_yarv_text(caller_yarv).unwrap()).unwrap();
    assert!(caller_ir
        .insts
        .iter()
        .any(|i| matches!(i, Inst::GuardNotEq { .. })));

    // Polished (dynamic CallSlot): invalidating slot 1 propagates RUBY_QUNDEF via GuardNotEq!
    {
        let tmp = TempSlab::new("send_polished");
        let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
        let k1 = SlotKey::from_parts("ruby:4.0:M#helper", callee_yarv.as_bytes(), 1);
        let k2 = SlotKey::from_parts("ruby:4.0:M#main", caller_yarv.as_bytes(), 1);
        engine
            .paint_tiered(1, k1, CoatQuality::Polished, &callee_ir)
            .unwrap();
        engine
            .paint_tiered(2, k2, CoatQuality::Polished, &caller_ir)
            .unwrap();

        assert_eq!(
            engine.call(2, int2fix(6), int2fix(7), RUBY_QUNDEF),
            (int2fix(43), 0)
        );

        assert_eq!(engine.invalidate(1).unwrap(), vec![1]);
        // Slot 2 calls slot 1 -> gets RUBY_QUNDEF -> GuardNotEq triggers caller deopt!
        assert_eq!(
            engine.call(2, int2fix(6), int2fix(7), RUBY_QUNDEF),
            (RUBY_QUNDEF, 2)
        );
    }

    // Sealed (inlined): invalidating slot 1 cascades directly to slot 2!
    {
        let tmp = TempSlab::new("send_sealed");
        let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
        let k1 = SlotKey::from_parts("ruby:4.0:M#helper", callee_yarv.as_bytes(), 1);
        let k2 = SlotKey::from_parts("ruby:4.0:M#main", caller_yarv.as_bytes(), 1);
        engine
            .paint_tiered(1, k1, CoatQuality::Sealed, &callee_ir)
            .unwrap();
        engine
            .paint_tiered(2, k2, CoatQuality::Sealed, &caller_ir)
            .unwrap();

        assert_eq!(
            engine.call(2, int2fix(6), int2fix(7), RUBY_QUNDEF),
            (int2fix(43), 0)
        );
        assert_eq!(engine.invalidate(1).unwrap(), vec![1, 2]);
        assert_eq!(engine.quality(2), CoatQuality::Dry);
    }
}

#[test]
fn yarv_parser_rejects_unsupported_opcode_cleanly() {
    let bad = "HEADER 1 1\nUNSUPPORTED_DEFINECLASS\nLEAVE\n";
    let err = parse_yarv_text(bad).expect_err("must reject unknown opcode");
    assert_eq!(
        err,
        YarvError::UnsupportedOpcode("UNSUPPORTED_DEFINECLASS".to_string())
    );
}

#[test]
fn yarv_putself_uses_param_two_and_survives_inlining() {
    let callee_yarv = "\
HEADER 0 0
PUTSELF
LEAVE
";
    let caller_yarv = "\
HEADER 0 0
PUTSELF
SEND_SELF_SLOT 1 0
LEAVE
";
    let callee_ir = compile_yarv_to_ir(&parse_yarv_text(callee_yarv).unwrap()).unwrap();
    let caller_ir = compile_yarv_to_ir(&parse_yarv_text(caller_yarv).unwrap()).unwrap();

    let tmp = TempSlab::new("putself_param2");
    let mut engine = CodeKvEngine::open(&tmp.0, 32, 64 * 1024).expect("open");
    let k1 = SlotKey::from_parts("ruby:4.0:M#ret_self", callee_yarv.as_bytes(), 1);
    let k2 = SlotKey::from_parts("ruby:4.0:M#call_ret_self", caller_yarv.as_bytes(), 1);
    engine
        .paint_tiered(1, k1, CoatQuality::Sealed, &callee_ir)
        .unwrap();
    engine
        .paint_tiered(2, k2, CoatQuality::Sealed, &caller_ir)
        .unwrap();

    let sym_val = 0x1234_560c_i64;
    assert_eq!(
        engine.call_with_context(1, sym_val, core::ptr::null_mut(), 0, 0, RUBY_QUNDEF),
        (sym_val, 0)
    );
    assert_eq!(
        engine.call_with_context(2, sym_val, core::ptr::null_mut(), 0, 0, RUBY_QUNDEF),
        (sym_val, 0)
    );
}

#[test]
fn yarv_side_effect_method_has_no_guards_and_parses_rails_ops() {
    let yarv = "\
HEADER 1 1
PUTSELF
GETLOCAL 3
GETIVAR_HEX 4061
SETIVAR_HEX 4062
PUTSYM_HEX 6f6b
PUTSTR_FROZEN_HEX 6869
PUTSTR_MUT_HEX 2d
GETCONST 0 466f6f 426172
SWAP
TOPN 1
SETN 1
ADJUSTSTACK 2
NEWARRAY 2
NEWHASH 2
NOP
OPT_PLUS
OPT_EQ
BRANCHUNLESS 99
PUTSELF
GETLOCAL 3
SEND_RT 1 0 666f6f
LEAVE
LABEL 99
PUTNIL
LEAVE
";
    let iseq = parse_yarv_text(yarv).expect("parse rails ops");
    let ir = compile_yarv_for_slot(&iseq, None, 7).expect("compile rails ops");
    assert!(
        !ir.insts.iter().any(|i| matches!(
            i,
            Inst::GuardTagEq { .. } | Inst::GuardEq { .. } | Inst::GuardNotEq { .. }
        )),
        "side-effect methods must never emit speculative deopt guards"
    );
}
