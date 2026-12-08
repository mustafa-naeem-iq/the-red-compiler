use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use red_compiler::{CoatQuality, CodeKvEngine, PaintOutcome, SlotKey, VmContext};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab {
    path: PathBuf,
}

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "red_compiler_{}_{}_{}.red.dust",
            name,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&path);
        Self { path }
    }
}

impl Drop for TempSlab {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

unsafe extern "C" fn helper_mul(_ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    a.wrapping_mul(b)
}

#[cfg(target_arch = "aarch64")]
fn pic_primer_add() -> Vec<u8> {
    [0x8B010040u32, 0xD65F03C0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
}

#[cfg(target_arch = "aarch64")]
fn pic_polished_mad10() -> Vec<u8> {
    [0xD2800148u32, 0x9B012040, 0xD65F03C0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
}

#[cfg(target_arch = "aarch64")]
fn pic_sealed_call_helper0_plus1() -> Vec<u8> {
    [
        0xA9BF7BFDu32,
        0x910003FD,
        0xF9400408,
        0xF9400108,
        0xD63F0100,
        0x91000400,
        0xA8C17BFD,
        0xD65F03C0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect()
}

#[cfg(target_arch = "x86_64")]
fn pic_primer_add() -> Vec<u8> {
    vec![0x55, 0x48, 0x89, 0xE5, 0x48, 0x8D, 0x04, 0x16, 0x5D, 0xC3]
}

#[cfg(target_arch = "x86_64")]
fn pic_polished_mad10() -> Vec<u8> {
    vec![
        0x55, 0x48, 0x89, 0xE5, 0x48, 0x0F, 0xAF, 0xF2, 0x48, 0x8D, 0x46, 0x0A, 0x5D, 0xC3,
    ]
}

#[cfg(target_arch = "x86_64")]
fn pic_sealed_call_helper0_plus1() -> Vec<u8> {
    vec![
        0x55, 0x48, 0x89, 0xE5, 0x48, 0x8B, 0x47, 0x08, 0xFF, 0x10, 0x48, 0xFF, 0xC0, 0x5D, 0xC3,
    ]
}

#[test]
fn cold_dry_slot_uses_interpreter_trampoline() {
    let tmp = TempSlab::new("cold_dry");
    let engine = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("open engine");

    assert_eq!(engine.quality(0), CoatQuality::Dry);
    let (res, hits) = engine.call(0, 6, 7, -999);
    assert_eq!(res, -999);
    assert_eq!(hits, 1);
}

#[test]
fn progressive_wall_painting_executes_live_pic_and_calls_rt_helper() {
    let tmp = TempSlab::new("progressive");
    let mut engine = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("open engine");
    engine.register_helper(0, helper_mul);

    let key = SlotKey::from_parts("ruby:4.0:User#calc", b"iseq_v1", 1);

    // Primer: a + b
    let out = engine
        .paint(1, key, CoatQuality::Primer, &[], &pic_primer_add())
        .expect("paint primer");
    assert_eq!(out, PaintOutcome::Painted(CoatQuality::Primer));
    assert_eq!(engine.quality(1), CoatQuality::Primer);
    assert_eq!(engine.call(1, 6, 7, -1), (13, 0));

    // Polished: a * b + 10
    let out = engine
        .paint(1, key, CoatQuality::Polished, &[], &pic_polished_mad10())
        .expect("paint polished");
    assert_eq!(out, PaintOutcome::Painted(CoatQuality::Polished));
    assert_eq!(engine.quality(1), CoatQuality::Polished);
    assert_eq!(engine.call(1, 6, 7, -1), (52, 0));

    // Sealed: rt_helpers[0](ctx, a, b) + 1 -> 6 * 7 + 1 = 43
    let out = engine
        .paint(
            1,
            key,
            CoatQuality::Sealed,
            &[],
            &pic_sealed_call_helper0_plus1(),
        )
        .expect("paint sealed");
    assert_eq!(out, PaintOutcome::Painted(CoatQuality::Sealed));
    assert_eq!(engine.quality(1), CoatQuality::Sealed);
    assert_eq!(engine.call(1, 6, 7, -1), (43, 0));
}

#[test]
fn sealed_slot_skips_redundant_repaints_without_growing_slab_or_arena() {
    let tmp = TempSlab::new("sealed_skip");
    let mut engine = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("open engine");
    engine.register_helper(0, helper_mul);

    let key_v1 = SlotKey::from_parts("ruby:4.0:Math#op", b"v1", 1);
    assert_eq!(
        engine
            .paint(2, key_v1, CoatQuality::Polished, &[], &pic_polished_mad10())
            .expect("paint polished"),
        PaintOutcome::Painted(CoatQuality::Polished)
    );
    // Downgrade / equal paint at Polished must be skipped.
    assert_eq!(
        engine
            .paint(2, key_v1, CoatQuality::Primer, &[], &pic_primer_add())
            .expect("skip downgrade"),
        PaintOutcome::SkippedNotHigherQuality
    );
    assert_eq!(
        engine
            .paint(2, key_v1, CoatQuality::Polished, &[], &pic_polished_mad10())
            .expect("skip equal"),
        PaintOutcome::SkippedNotHigherQuality
    );

    // Upgrade to Sealed.
    assert_eq!(
        engine
            .paint(
                2,
                key_v1,
                CoatQuality::Sealed,
                &[],
                &pic_sealed_call_helper0_plus1()
            )
            .expect("paint sealed"),
        PaintOutcome::Painted(CoatQuality::Sealed)
    );

    let slab_len_before = engine.slab_file_len().expect("slab len");
    let arena_used_before = engine.arena_used();

    for q in [
        CoatQuality::Primer,
        CoatQuality::Polished,
        CoatQuality::Sealed,
    ] {
        assert_eq!(
            engine
                .paint(2, key_v1, q, &[], &pic_primer_add())
                .expect("skip sealed"),
            PaintOutcome::SkippedAlreadySealed
        );
    }
    assert_eq!(engine.slab_file_len().expect("slab len"), slab_len_before);
    assert_eq!(engine.arena_used(), arena_used_before);

    // New SlotKey (edited bytecode / bumped epoch) MUST repaint even if previously Sealed.
    let key_v2 = SlotKey::from_parts("ruby:4.0:Math#op", b"v2", 2);
    assert_eq!(
        engine
            .paint(2, key_v2, CoatQuality::Primer, &[], &pic_primer_add())
            .expect("repaint on new key"),
        PaintOutcome::Painted(CoatQuality::Primer)
    );
    assert_eq!(engine.call(2, 6, 7, -1), (13, 0));
}

#[test]
fn persists_across_engine_restart_with_zero_recompilation_and_fresh_addresses() {
    let tmp = TempSlab::new("persist_restart");
    let key = SlotKey::from_parts("ruby:4.0:Order#total", b"bytecode", 1);

    {
        let mut engine = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("open 1");
        engine.register_helper(0, helper_mul);
        assert_eq!(
            engine
                .paint(
                    5,
                    key,
                    CoatQuality::Sealed,
                    &[],
                    &pic_sealed_call_helper0_plus1()
                )
                .expect("paint"),
            PaintOutcome::Painted(CoatQuality::Sealed)
        );
        assert_eq!(engine.call(5, 6, 7, -1), (43, 0));
    }

    // Fresh engine instance (fresh ExecArena / ASLR simulation), zero paint() calls.
    let mut reopened = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("reopen");
    reopened.register_helper(0, helper_mul);
    assert_eq!(reopened.quality(5), CoatQuality::Sealed);
    assert_eq!(reopened.call(5, 6, 7, -1), (43, 0));
}

#[test]
fn cascading_reverse_dependency_hot_invalidation_persists_across_restart() {
    let tmp = TempSlab::new("cascade_invalidate");
    let k1 = SlotKey::from_parts("ruby:4.0:Callee#leaf", b"leaf", 1);
    let k2 = SlotKey::from_parts("ruby:4.0:Caller#root", b"root", 1);

    {
        let mut engine = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("open 1");
        engine
            .paint(1, k1, CoatQuality::Sealed, &[], &pic_primer_add())
            .expect("paint callee");
        engine
            .paint(2, k2, CoatQuality::Sealed, &[1], &pic_polished_mad10())
            .expect("paint caller");

        assert_eq!(engine.call(1, 3, 4, -1), (7, 0));
        assert_eq!(engine.call(2, 3, 4, -1), (22, 0));

        let invalidated = engine.invalidate(1).expect("invalidate callee");
        assert_eq!(invalidated, vec![1, 2]);
        assert_eq!(engine.quality(1), CoatQuality::Dry);
        assert_eq!(engine.quality(2), CoatQuality::Dry);
        assert_eq!(engine.call(1, 3, 4, -77), (-77, 1));
        assert_eq!(engine.call(2, 3, 4, -88), (-88, 1));
    }

    let reopened = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("reopen");
    assert_eq!(reopened.quality(1), CoatQuality::Dry);
    assert_eq!(reopened.quality(2), CoatQuality::Dry);
    assert_eq!(reopened.call(1, 3, 4, -77), (-77, 1));
    assert_eq!(reopened.call(2, 3, 4, -88), (-88, 1));
}

#[test]
fn self_heals_corrupted_or_truncated_tail_record_after_simulated_crash() {
    let tmp = TempSlab::new("crash_heal");
    let key = SlotKey::from_parts("ruby:4.0:Safe#fn", b"safe", 1);

    let clean_len = {
        let mut engine = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("open 1");
        engine
            .paint(3, key, CoatQuality::Sealed, &[], &pic_polished_mad10())
            .expect("paint");
        engine.slab_file_len().expect("clean len")
    };

    // Simulate mid-write crash by appending 23 corrupt bytes to the slab tail.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&tmp.path)
            .expect("open append");
        f.write_all(&[
            0x52, 0x53, 0x4C, 0x54, 0x01, 0x03, 0x00, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4, 5,
            6, 7, 8, 9, 10, 11,
        ])
        .expect("write garbage tail");
        f.sync_data().expect("sync garbage");
    }
    assert!(std::fs::metadata(&tmp.path).unwrap().len() > clean_len);

    let healed = CodeKvEngine::open(&tmp.path, 64, 64 * 1024).expect("reopen heals tail");
    assert_eq!(healed.slab_file_len().expect("healed len"), clean_len);
    assert_eq!(healed.quality(3), CoatQuality::Sealed);
    assert_eq!(healed.call(3, 6, 7, -1), (52, 0));
}
