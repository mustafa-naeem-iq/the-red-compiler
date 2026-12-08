# The Red Compiler

A cross-language JIT/AOT hybrid raw machine-code slab cache and monotonic convergence engine written in zero-dependency Rust (`red_compiler`).

## Architecture

- **`RawSlabFile` (`src/slab.rs`):** Append-only, two-phase committed, CRC32-verified `.redslab` (`REDSLAB1`) binary log for stateless position-independent machine code and invalidation tombstones, with automatic truncated-tail self-healing on recovery.
- **`ExecArena` (`src/arena.rs`):** `W^X`-compliant executable memory arena (`MAP_JIT` + `pthread_jit_write_protect_np` on `darwin/arm64`, `mmap` + `mprotect` on `linux`) with explicit I-cache invalidation.
- **`DispatchTable` & `VmContext` (`src/dispatch.rs`):** Lock-free atomic dispatch slots and ASLR-safe runtime helper indirection (`[ctx + 8]`) with `O(1)` fallback to `default_interpreter_trampoline`.
- **`CodeKvEngine` (`src/engine.rs`):** Monotonic `CoatQuality` progression (`Dry -> Primer -> Polished -> Sealed`) that skips `Sealed` slots in `O(1)` and performs transitive reverse-dependency invalidation when inlined callees are invalidated.

## Build & Test

```bash
cargo test
```
