use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use red_compiler::codegen::compile_host;
use red_compiler::yarv::{int2fix, RUBY_QFALSE, RUBY_QNIL, RUBY_QTRUE, RUBY_QUNDEF};
use red_compiler::{
    compile_yarv_with_runtime, compile_zend_with_runtime, parse_yarv_text, parse_zend_text,
    zend_as_long, zend_bool, zend_long, zend_non_numeric_str, zend_null, zend_numeric_str,
    CoatQuality, CodeKvEngine, Inst, RuntimeCatalog, SlotKey, ZEND_IS_TRUE,
};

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

#[test]
fn test_clang_lifts_mri_and_zend_c_runtimes_into_validated_red_ir() {
    let mri = RuntimeCatalog::mri_builtin().expect("lift mri_runtime.c");
    let zend = RuntimeCatalog::zend_builtin().expect("lift zend_runtime.c");

    let expected_ops = [
        "const_int",
        "const_bool",
        "const_null",
        "const_undef",
        "is_truthy",
        "add",
        "sub",
        "mul",
        "lt",
        "le",
        "gt",
        "ge",
        "eq",
        "neq",
    ];

    for op in expected_ops {
        let mri_ir = mri
            .handler(op)
            .unwrap_or_else(|e| panic!("mri {op}: {e:?}"));
        mri_ir.validate().unwrap();
        let zend_ir = zend
            .handler(op)
            .unwrap_or_else(|e| panic!("zend {op}: {e:?}"));
        zend_ir.validate().unwrap();
    }

    let mri_add = mri.handler("add").unwrap();
    assert!(
        mri_add.insts.iter().any(|i| matches!(
            i,
            Inst::GuardTagEq {
                mask: 1,
                expected: 1,
                ..
            }
        )),
        "MRI add must synthesize low-bit Fixnum guard from C: {:?}",
        mri_add.insts
    );

    let zend_add = zend.handler("add").unwrap();
    assert!(
        zend_add.insts.iter().any(|i| matches!(
            i,
            Inst::GuardTagEq {
                mask: 13,
                expected: 4,
                ..
            }
        )),
        "Zend add must synthesize bitmask (tag & 13 == 4) allowing IS_LONG | IS_STR_NUMERIC: {:?}",
        zend_add.insts
    );
}

#[test]
fn test_same_program_divergent_physics_string_plus_int_and_equality() {
    let mri = RuntimeCatalog::mri_builtin().unwrap();
    let zend = RuntimeCatalog::zend_builtin().unwrap();

    // Equivalent guest bytecode for `def f(a, b); a + b; end` and `def eq(a, b); a == b; end`
    let yarv_add =
        parse_yarv_text("HEADER 2 2\nGETLOCAL 4\nGETLOCAL 3\nOPT_PLUS\nLEAVE\n").unwrap();
    let yarv_eq = parse_yarv_text("HEADER 2 2\nGETLOCAL 4\nGETLOCAL 3\nOPT_EQ\nLEAVE\n").unwrap();

    let zend_add =
        parse_zend_text("HEADER 4 2\nRECV 0 0\nRECV 1 1\nADD 2 $0 $1\nRETURN $2\n").unwrap();
    let zend_eq =
        parse_zend_text("HEADER 4 2\nRECV 0 0\nRECV 1 1\nIS_EQUAL 2 $0 $1\nRETURN $2\n").unwrap();

    let slab = temp_slab_path("divergent_add_eq");
    let mut engine = CodeKvEngine::open(&slab, 16, 128 * 1024).unwrap();
    engine
        .paint_tiered(
            0,
            SlotKey::from_parts("mri", b"add", 1),
            CoatQuality::Sealed,
            &compile_yarv_with_runtime(&yarv_add, &mri).unwrap(),
        )
        .unwrap();
    engine
        .paint_tiered(
            1,
            SlotKey::from_parts("mri", b"eq", 1),
            CoatQuality::Sealed,
            &compile_yarv_with_runtime(&yarv_eq, &mri).unwrap(),
        )
        .unwrap();
    engine
        .paint_tiered(
            2,
            SlotKey::from_parts("zend", b"add", 1),
            CoatQuality::Sealed,
            &compile_zend_with_runtime(&zend_add, &zend).unwrap(),
        )
        .unwrap();
    engine
        .paint_tiered(
            3,
            SlotKey::from_parts("zend", b"eq", 1),
            CoatQuality::Sealed,
            &compile_zend_with_runtime(&zend_eq, &zend).unwrap(),
        )
        .unwrap();

    // 5 + 2 == 7 natively in BOTH runtimes.
    assert_eq!(
        engine.call(0, int2fix(5), int2fix(2), RUBY_QUNDEF),
        (int2fix(7), 0)
    );
    assert_eq!(
        engine.call(2, zend_long(5), zend_long(2), -1),
        (zend_long(7), 0)
    );

    // Numeric string `"5" + 2`:
    // Ruby MRI rejects coercion (even pointer / non-Fixnum tag 0x08 -> deopt!)
    assert_eq!(
        engine.call(0, 0x58, int2fix(2), RUBY_QUNDEF),
        (RUBY_QUNDEF, 1)
    );
    // PHP Zend coerces `"5" + 2` natively into IS_LONG(7)!
    assert_eq!(
        engine.call(2, zend_numeric_str(5), zend_long(2), -1),
        (zend_long(7), 0)
    );

    // Non-numeric string `"hello" + 2` deopts in PHP Zend too.
    assert_eq!(
        engine.call(2, zend_non_numeric_str(true), zend_long(2), -999),
        (-999, 1)
    );

    // `"5" == 5`: PHP loose equality returns IS_TRUE, Ruby Fixnum eq deopts on string tag.
    assert_eq!(
        engine.call(3, zend_numeric_str(5), zend_long(5), -1),
        (ZEND_IS_TRUE, 0)
    );
    assert_eq!(
        engine.call(1, 0x58, int2fix(5), RUBY_QUNDEF),
        (RUBY_QUNDEF, 1)
    );

    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_same_branch_divergent_truthiness_physics_zero_and_numeric_zero_string() {
    let mri = RuntimeCatalog::mri_builtin().unwrap();
    let zend = RuntimeCatalog::zend_builtin().unwrap();

    // `if (a) return 100 else return 200`
    let yarv_if = parse_yarv_text(
        "HEADER 1 1\nGETLOCAL 3\nBRANCHUNLESS 1\nPUTFIX 100\nLEAVE\nLABEL 1\nPUTFIX 200\nLEAVE\n",
    )
    .unwrap();
    let zend_if =
        parse_zend_text("HEADER 2 1\nRECV 0 0\nJMPZ $0 1\nRETURN 100\nLABEL 1\nRETURN 200\n")
            .unwrap();

    let slab = temp_slab_path("divergent_truthy");
    let mut engine = CodeKvEngine::open(&slab, 16, 128 * 1024).unwrap();
    engine
        .paint_tiered(
            0,
            SlotKey::from_parts("mri", b"if", 1),
            CoatQuality::Sealed,
            &compile_yarv_with_runtime(&yarv_if, &mri).unwrap(),
        )
        .unwrap();
    engine
        .paint_tiered(
            1,
            SlotKey::from_parts("zend", b"if", 1),
            CoatQuality::Sealed,
            &compile_zend_with_runtime(&zend_if, &zend).unwrap(),
        )
        .unwrap();

    // Integer 0: Ruby says TRUTHY (100), PHP says FALSY (200)!
    assert_eq!(
        engine.call(0, int2fix(0), 0, RUBY_QUNDEF),
        (int2fix(100), 0)
    );
    assert_eq!(engine.call(1, zend_long(0), 0, -1), (zend_long(200), 0));

    // PHP `"0"` and `""` are falsy -> 200; `"5"` is truthy -> 100.
    assert_eq!(
        engine.call(1, zend_numeric_str(0), 0, -1),
        (zend_long(200), 0)
    );
    assert_eq!(
        engine.call(1, zend_non_numeric_str(false), 0, -1),
        (zend_long(200), 0)
    );
    assert_eq!(
        engine.call(1, zend_numeric_str(5), 0, -1),
        (zend_long(100), 0)
    );

    // nil/false vs null/false -> falsy (200) in both.
    assert_eq!(
        engine.call(0, RUBY_QFALSE, 0, RUBY_QUNDEF),
        (int2fix(200), 0)
    );
    assert_eq!(engine.call(0, RUBY_QNIL, 0, RUBY_QUNDEF), (int2fix(200), 0));
    assert_eq!(
        engine.call(0, RUBY_QTRUE, 0, RUBY_QUNDEF),
        (int2fix(100), 0)
    );
    assert_eq!(engine.call(1, zend_bool(false), 0, -1), (zend_long(200), 0));
    assert_eq!(engine.call(1, zend_null(), 0, -1), (zend_long(200), 0));
    assert_eq!(engine.call(1, zend_bool(true), 0, -1), (zend_long(100), 0));

    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_divergent_overflow_physics_63bit_mri_vs_60bit_zend() {
    let mri = RuntimeCatalog::mri_builtin().unwrap();
    let zend = RuntimeCatalog::zend_builtin().unwrap();

    let yarv_add =
        parse_yarv_text("HEADER 2 2\nGETLOCAL 4\nGETLOCAL 3\nOPT_PLUS\nLEAVE\n").unwrap();
    let zend_add =
        parse_zend_text("HEADER 4 2\nRECV 0 0\nRECV 1 1\nADD 2 $0 $1\nRETURN $2\n").unwrap();

    let slab = temp_slab_path("divergent_overflow");
    let mut engine = CodeKvEngine::open(&slab, 16, 128 * 1024).unwrap();
    engine
        .paint_tiered(
            0,
            SlotKey::from_parts("mri", b"add", 1),
            CoatQuality::Sealed,
            &compile_yarv_with_runtime(&yarv_add, &mri).unwrap(),
        )
        .unwrap();
    engine
        .paint_tiered(
            1,
            SlotKey::from_parts("zend", b"add", 1),
            CoatQuality::Sealed,
            &compile_zend_with_runtime(&zend_add, &zend).unwrap(),
        )
        .unwrap();

    let val = 1i64 << 58; // 2^58 + 2^58 = 2^59: fits 63-bit MRI Fixnum, overflows 60-bit signed zval!
    assert_eq!(
        engine.call(0, int2fix(val), int2fix(val), RUBY_QUNDEF),
        (int2fix(1i64 << 59), 0)
    );
    assert_eq!(
        engine.call(1, zend_long(val), zend_long(val), -777),
        (-777, 1)
    );

    // 2^61 + 2^61 = 2^62 overflows 63-bit signed Ruby Fixnum -> deopts to Bignum.
    let big = 1i64 << 61;
    assert_eq!(
        engine.call(0, int2fix(big), int2fix(big), RUBY_QUNDEF),
        (RUBY_QUNDEF, 1)
    );

    let _ = std::fs::remove_file(&slab);
}

#[test]
fn test_sealed_hot_loops_for_both_lifted_runtimes_hoist_guards_and_persist_in_red_dust() {
    let mri = RuntimeCatalog::mri_builtin().unwrap();
    let zend = RuntimeCatalog::zend_builtin().unwrap();

    // Bottom-tested loop matching CRuby YARV and PHP Zend 3-address opcodes:
    // acc = 0; i = 0; while i < n; acc += step; i += 1; end; return acc
    let yarv_loop = parse_yarv_text(
        "HEADER 4 2\n\
         PUTFIX 0\nSETLOCAL 4\n\
         PUTFIX 0\nSETLOCAL 3\n\
         JUMP 2\n\
         LABEL 1\n\
         GETLOCAL 4\nGETLOCAL 5\nOPT_PLUS\nSETLOCAL 4\n\
         GETLOCAL 3\nPUTFIX 1\nOPT_PLUS\nSETLOCAL 3\n\
         LABEL 2\n\
         GETLOCAL 3\nGETLOCAL 6\nOPT_LT\nBRANCHIF 1\n\
         GETLOCAL 4\nLEAVE\n",
    )
    .unwrap();

    let zend_loop = parse_zend_text(
        "HEADER 6 2\n\
         RECV 0 0\nRECV 1 1\n\
         ASSIGN 2 0\nASSIGN 3 0\n\
         JMP 2\n\
         LABEL 1\n\
         ADD 2 $2 $1\n\
         ADD 3 $3 1\n\
         LABEL 2\n\
         IS_SMALLER 4 $3 $0\n\
         JMPNZ $4 1\n\
         RETURN $2\n",
    )
    .unwrap();

    let mri_ir = compile_yarv_with_runtime(&yarv_loop, &mri).unwrap();
    let zend_ir = compile_zend_with_runtime(&zend_loop, &zend).unwrap();

    let slab = temp_slab_path("lifted_loops_shared_slab");
    {
        let mut engine = CodeKvEngine::open(&slab, 16, 128 * 1024).unwrap();
        let mri_key = SlotKey::from_parts("mri", b"loop_sum", 1);
        let zend_key = SlotKey::from_parts("zend", b"loop_sum", 1);

        let mut primer_opt = mri_ir.clone();
        primer_opt = red_compiler::opt::optimize_for_coat(
            0,
            &primer_opt,
            CoatQuality::Primer,
            &Default::default(),
        )
        .unwrap()
        .func;
        let primer_len = compile_host(&primer_opt).unwrap().len();

        engine
            .paint_tiered(0, mri_key, CoatQuality::Primer, &mri_ir)
            .unwrap();
        engine
            .paint_tiered(0, mri_key, CoatQuality::Sealed, &mri_ir)
            .unwrap();

        engine
            .paint_tiered(1, zend_key, CoatQuality::Primer, &zend_ir)
            .unwrap();
        engine
            .paint_tiered(1, zend_key, CoatQuality::Sealed, &zend_ir)
            .unwrap();

        let mut sealed_opt = mri_ir.clone();
        sealed_opt = red_compiler::opt::optimize_for_coat(
            0,
            &sealed_opt,
            CoatQuality::Sealed,
            &Default::default(),
        )
        .unwrap()
        .func;
        let sealed_len = compile_host(&sealed_opt).unwrap().len();
        assert!(
            sealed_len <= primer_len,
            "expected Sealed codegen ({sealed_len}) <= Primer ({primer_len})"
        );

        assert_eq!(
            engine.call(0, int2fix(1000), int2fix(3), RUBY_QUNDEF),
            (int2fix(3000), 0)
        );
        assert_eq!(
            engine.call(1, zend_long(1000), zend_long(3), -1),
            (zend_long(3000), 0)
        );
    }

    // Reopen from shared red.dust and execute both Ruby MRI (Slot 0) and PHP Zend (Slot 1).
    let engine = CodeKvEngine::open(&slab, 16, 128 * 1024).unwrap();
    assert_eq!(engine.quality(0), CoatQuality::Sealed);
    assert_eq!(engine.quality(1), CoatQuality::Sealed);
    let (mri_res, mri_hits) = engine.call(0, int2fix(1000), int2fix(3), RUBY_QUNDEF);
    assert_eq!(mri_res, int2fix(3000));
    assert_eq!(mri_hits, 0);

    let (zend_res, zend_hits) = engine.call(1, zend_long(1000), zend_long(3), -1);
    assert_eq!(zend_as_long(zend_res), 3000);
    assert_eq!(zend_hits, 0);

    let _ = std::fs::remove_file(&slab);
}
