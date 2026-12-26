# The Red Compiler

A zero-dependency Rust (`red_compiler`) JIT/AOT compiler, persistent machine-code slab cache (`red.dust`), and BEAM-style actor runtime with a standalone Ruby frontend.

> **Status:** Active `0.1.0` prototype. Primarily developed and benchmarked on Apple Silicon (`darwin/arm64`). Zero external crates in `Cargo.toml`.

## Architecture

### Core Engine (`src/red_core/`)

- **Compilation & Caching:**
  - `ir.rs` / `opt.rs` / `codegen.rs` — Custom Red IR, optimizer (including LICM with dominance checks), and direct PIC machine-code generation with callee-saved register allocation.
  - `slab.rs` (`RawSlabFile`) — Append-only, two-phase committed, CRC32-verified `red.dust` (`REDDUST1`) binary log for stateless position-independent machine code, invalidation tombstones, and truncated-tail self-healing.
  - `arena.rs` (`ExecArena`) — `W^X`-compliant executable memory arena (`MAP_JIT` + `pthread_jit_write_protect_np` on `darwin/arm64`, `mmap` + `mprotect` on `linux`) with I-cache invalidation.
  - `dispatch.rs` (`DispatchTable`, `VmContext`) — Lock-free atomic dispatch slots and ASLR-safe runtime helper indirection with `O(1)` fallback to the interpreter trampoline.
  - `engine.rs` (`CodeKvEngine`) — Monotonic `CoatQuality` progression (`Dry → Primer → Polished → Sealed`) with atomic slot swaps for live hot-reload and transitive reverse-dependency invalidation.
  - `pkg.rs` (`RedPkg`) — Portable `.red.pkg` packaging and relocation for sharing compiled libraries, classes, and methods across projects.
- **Actor Runtime & Memory:**
  - `actor/` (`mod.rs`, `runtime.rs`, `helpers.rs`) — Sharded `ActorTable` with bounded dead-actor eviction, work-stealing scheduler (`1..=16` workers), links/monitors/supervisors, selective receive via stackless coroutines, and `136` runtime helper slots (`ACTOR_HELPER_*`).
  - `value/` (`mod.rs`, `arena.rs`) — Tagged `RedValue` representation backed by a lazy contiguous bump/slab `HeapArena` with `dead_bytes`-triggered Cheney compacting GC (default cap: `2,097,152` objects per actor).
- **I/O, Interop & Diagnostics:**
  - `io_reactor.rs` — Sharded async `kqueue`/`epoll` reactor for TCP/TLS sockets and timers.
  - `nif.rs` / `pg.rs` — `DirtyIo` NIF execution pool with SQLite and PostgreSQL (dual `libpq` / built-in Wire v3.0 with SCRAM-SHA-256).
  - `port.rs` / `ffi.rs` — Supervised polyglot port worker pools and FFI boundary.
  - `dist.rs` / `tls.rs` — Multi-node actor distribution over TLS with shared-cookie auth.
  - `regex_engine.rs` — Built-in zero-dependency regex engine.
  - `diagnostics.rs` — `rustc`-style diagnostics with source spans and backtraces.

### Language Frontends (`src/frontends/`)

- **Standalone Ruby (`src/frontends/ruby/ruby_frontend/`):** Modular lexer, parser, AST, analyzer, coroutine transform, expression/function lowering, and loader (closures, `yield`, exceptions, regex, `::` namespaces, `require`, gem compatibility features).
- **Legacy Frontends (`src/frontends/legacy/`, gated by `legacy-frontends` / `cruby-ext`):** CRuby YARV lowering, PHP Zend lowering, and C-to-LLVM-IR runtime lifter.

### Standard Library & Examples

- `stdlib/` — Self-hosted pure-Ruby modules: `core.rb`, `actor.rb`, `web.rb`, `db.rb`, `stdlib.rb`.
- `examples/` — `actor_ping_pong.rb`, `actor_http_server.rb`, `http_sqlite_server.rb`, and `prod_edge_service/`.
- `workers/` — Sample Python and Ruby port workers.
- `tests/` — 33 integration test suites covering IR, optimization, slab cache, `HeapArena` GC, actors, `IoReactor`, NIFs (SQLite/PostgreSQL), ports, TLS distribution, `.red.pkg`, hot-reload, diagnostics, and Ruby language features.

## CLI Usage

```bash
# Run a Ruby program on the actor runtime
red run [--slab <path>] [--pkg <lib.red.pkg>]... [--workers <n>] [--timeout-ms <ms>] \
  [--max-heap-objects <n>] [--port <name>=<n>:<p>[:a]] [--port-timeout-ms <ms>] \
  [--node <name> --cookie <secret> --node-listen <addr> --node-cert <pem> --node-key <pem> [--connect <addr>]...] \
  [--serve] [--watch] <file.rb>

# Compile and persist machine code into a red.dust slab cache
red build [--slab <path>] <file.rb>

# Pack a Ruby library into a portable .red.pkg bundle
red pack [--name <name>] [-o <out.red.pkg>] <file.rb>
```

## Feature Flags

| Feature | Default | Description |
|---|---|---|
| `legacy-frontends` | Yes | Enables `yarv`, `zend`, and `runtime_lifter` modules |
| `cruby-ext` | No | Enables `legacy-frontends` plus the CRuby extension module (`cruby`) |

Build the standalone `red` binary without legacy frontends:

```bash
cargo check --no-default-features --bin red
```

## Build & Test

```bash
cargo test
```

## License

[MIT](LICENSE)
