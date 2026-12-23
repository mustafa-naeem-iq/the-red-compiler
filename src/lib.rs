pub mod frontends;
pub mod red_core;

// Flat compatibility re-exports preserving the crate-root module layout across
// Red Core (`src/red_core/`) and pluggable language frontends (`src/frontends/`).
#[cfg(feature = "cruby-ext")]
pub use frontends::legacy::cruby;
#[cfg(feature = "legacy-frontends")]
pub use frontends::legacy::{runtime_lifter, yarv, zend};
pub use frontends::ruby::ruby_frontend;
pub use red_core::{
    actor, arena, codegen, diagnostics, dispatch, dist, engine, hash, io_reactor, ir, nif, opt,
    pkg, port, regex_engine, slab, value,
};
pub(crate) use red_core::{ffi, pg, sys, tls};

pub use actor::{
    ActorCrashInfo, ActorId, ActorMessage, ActorMetrics, ActorStatus, ActorSystem, DispatchTarget,
    ExitReason, RestartStrategy, SlotDebugInfo, SupervisorGroupId, SupervisorPolicy,
    ACTOR_ABORT_SENTINEL, ACTOR_HELPER_ARR_GET,
    ACTOR_HELPER_ARR_JOIN, ACTOR_HELPER_ARR_LEN, ACTOR_HELPER_ARR_NEW, ACTOR_HELPER_ARR_PUSH,
    ACTOR_HELPER_ARR_SET, ACTOR_HELPER_BLOCK_CURRENT, ACTOR_HELPER_BLOCK_POP,
    ACTOR_HELPER_BLOCK_PUSH, ACTOR_HELPER_CLOSURE_CALL, ACTOR_HELPER_CLOSURE_ENV_GET,
    ACTOR_HELPER_CLOSURE_NEW, ACTOR_HELPER_CORO_SUSPEND, ACTOR_HELPER_CORO_TAKE_FRAME,
    ACTOR_HELPER_CRASH, ACTOR_HELPER_EMPTY, ACTOR_HELPER_FLOAT_FROM_BITS, ACTOR_HELPER_HAS_EXC,
    ACTOR_HELPER_HAS_KEY, ACTOR_HELPER_HEAP_ALLOC, ACTOR_HELPER_HEAP_LOAD, ACTOR_HELPER_HEAP_STORE,
    ACTOR_HELPER_INCLUDE, ACTOR_HELPER_INDEX_GET, ACTOR_HELPER_INDEX_SET, ACTOR_HELPER_INT_DIV,
    ACTOR_HELPER_INT_MOD, ACTOR_HELPER_IS_A, ACTOR_HELPER_LEN, ACTOR_HELPER_LINK,
    ACTOR_HELPER_MAP_DELETE, ACTOR_HELPER_MAP_GET, ACTOR_HELPER_MAP_KEYS, ACTOR_HELPER_MAP_LEN,
    ACTOR_HELPER_MAP_NEW, ACTOR_HELPER_MAP_SET, ACTOR_HELPER_MAP_VALUES, ACTOR_HELPER_MONITOR,
    ACTOR_HELPER_MRI_TO_ZEND, ACTOR_HELPER_NIF_CALL_ASYNC, ACTOR_HELPER_NIF_CALL_SYNC,
    ACTOR_HELPER_NODES, ACTOR_HELPER_NODE_CONNECT, ACTOR_HELPER_NODE_SELF, ACTOR_HELPER_OBJ_CLASS,
    ACTOR_HELPER_OBJ_GET_FIELD, ACTOR_HELPER_OBJ_GET_SLOT, ACTOR_HELPER_OBJ_NEW,
    ACTOR_HELPER_OBJ_NEW_SIZED, ACTOR_HELPER_OBJ_SET_FIELD, ACTOR_HELPER_OBJ_SET_SLOT,
    ACTOR_HELPER_PHP_ADD, ACTOR_HELPER_PHP_TRUTHY, ACTOR_HELPER_POP_ARG, ACTOR_HELPER_PORT_CALL,
    ACTOR_HELPER_PORT_CALL_ASYNC, ACTOR_HELPER_PUSH, ACTOR_HELPER_PUSH_ARG, ACTOR_HELPER_PUTS,
    ACTOR_HELPER_RAISE, ACTOR_HELPER_RANGE_BOUNDS, ACTOR_HELPER_RANGE_NEW,
    ACTOR_HELPER_RANGE_NEW_EXCL, ACTOR_HELPER_RANGE_TO_A, ACTOR_HELPER_RECV_TRY,
    ACTOR_HELPER_REGEX_GSUB, ACTOR_HELPER_REGEX_MATCH, ACTOR_HELPER_REGEX_MATCH_BOOL,
    ACTOR_HELPER_REGEX_MATCH_INDEX, ACTOR_HELPER_REGEX_NEW, ACTOR_HELPER_REGEX_SCAN,
    ACTOR_HELPER_REGEX_SOURCE, ACTOR_HELPER_REGEX_SUB,
    ACTOR_HELPER_ARG_COUNT, ACTOR_HELPER_ARR_EXTEND, ACTOR_HELPER_ARR_SLICE,
    ACTOR_HELPER_HTTP_PARSE_REQUEST, ACTOR_HELPER_HTTP_PARSE_STREAM,
    ACTOR_HELPER_MAP_MERGE, ACTOR_HELPER_PUSH_ARGS_ARRAY,
    ACTOR_HELPER_REGISTER, ACTOR_HELPER_RESCUE_ENTER, ACTOR_HELPER_RESCUE_EXIT,
    ACTOR_HELPER_RUBY_ADD, ACTOR_HELPER_RUBY_CLASS, ACTOR_HELPER_RUBY_DIV, ACTOR_HELPER_RUBY_LT,
    ACTOR_HELPER_RUBY_MUL, ACTOR_HELPER_RUBY_SUB, ACTOR_HELPER_SELF_PID, ACTOR_HELPER_SEND,
    ACTOR_HELPER_SEND_AFTER, ACTOR_HELPER_SEND_VAL, ACTOR_HELPER_SPAWN,
    ACTOR_HELPER_SPAWN_SUPERVISED, ACTOR_HELPER_STR_CONCAT, ACTOR_HELPER_STR_CONTAINS,
    ACTOR_HELPER_STR_ENDS_WITH, ACTOR_HELPER_STR_FREEZE, ACTOR_HELPER_STR_FROM_SYM,
    ACTOR_HELPER_STR_LEN, ACTOR_HELPER_STR_PUSH, ACTOR_HELPER_STR_REPLACE, ACTOR_HELPER_STR_SPLIT,
    ACTOR_HELPER_STR_STARTS_WITH, ACTOR_HELPER_STR_STRIP, ACTOR_HELPER_TAKE_EXC,
    ACTOR_HELPER_TCP_CLOSE, ACTOR_HELPER_TCP_CONNECT, ACTOR_HELPER_TCP_LISTEN,
    ACTOR_HELPER_TCP_LOCAL_PORT, ACTOR_HELPER_TCP_WRITE, ACTOR_HELPER_TLS_LISTEN,
    ACTOR_HELPER_TO_F, ACTOR_HELPER_TO_I, ACTOR_HELPER_TO_STR, ACTOR_HELPER_TRAP_EXIT,
    ACTOR_HELPER_TYPE_OF, ACTOR_HELPER_VAL_EQ, ACTOR_HELPER_WHEREIS, ACTOR_HELPER_WHEREIS_REMOTE,
    ACTOR_HELPER_DYNAMIC_RESPOND_TO, ACTOR_HELPER_DYNAMIC_SEND, ACTOR_HELPER_FRAME_POP,
    ACTOR_HELPER_FRAME_PUSH, ACTOR_HELPER_MAP_ENTRY_KEY, ACTOR_HELPER_MAP_ENTRY_VAL,
    ACTOR_HELPER_SET_LINE, ACTOR_HELPER_ZEND_TO_MRI,
};
pub use diagnostics::{render_diagnostic, stderr_supports_color, BacktraceFrame, Diagnostic, SourceMap, SourceSpan};
pub use dispatch::{SlotFn, VmContext};
pub use dist::NodeConfig;
pub use engine::{CodeKvEngine, CompactionStats, PaintOutcome};
pub use hash::{SlotId, SlotKey};
pub use io_reactor::{IoMetrics, SocketId};
pub use ir::{Inst, IrBuilder, IrError, IrFunction, LabelId, SelectCond, VReg};
pub use nif::{NifFn, NifKind};
pub use opt::OptResult;
pub use pkg::{
    apply_relocations, link_and_load_pkg, IrRelocation, LinkedPkgInfo, PkgFunction, RedPkg,
    RelocKind,
};
pub use port::{PortMetrics, PortPoolConfig};
pub use ruby_frontend::{
    load_ruby_file, load_ruby_file_with_pkgs, load_ruby_program, pack_ruby_file, pack_ruby_program,
    preprocess_ruby_file, reload_ruby_file_if_changed, reload_ruby_file_if_changed_with_pkgs,
    run_ruby_main, LoadedRubyProgram, RubyFrontendError,
};
#[cfg(feature = "legacy-frontends")]
pub use runtime_lifter::{compile_c_to_llvm_ir, LifterError, RuntimeCatalog};
pub use slab::{CoatQuality, ManifestFileEntry, SlabManifest};
pub use sys::install_shutdown_signal_flag;
pub use value::{
    class_shape, intern_symbol, register_class_ancestors, register_class_shape,
    restore_manifest_runtime_state, snapshot_class_ancestors_named, snapshot_shapes,
    snapshot_symbols, symbol_name, ActorHeap, DetachedValue, HeapError, HeapObject, RedValue,
    DEFAULT_MAX_ACTOR_OBJECTS, DEFAULT_MAX_ACTOR_WORDS, RED_FALSE, RED_NIL, RED_TRUE,
    RED_TYPE_ARRAY, RED_TYPE_BOOL, RED_TYPE_CLOSURE, RED_TYPE_FLOAT,
    RED_TYPE_FROZEN_BIN, RED_TYPE_INT, RED_TYPE_MAP, RED_TYPE_NIL, RED_TYPE_OBJECT, RED_TYPE_PID,
    RED_TYPE_RANGE, RED_TYPE_REGEX, RED_TYPE_STR, RED_TYPE_SYM, RED_UNDEF,
};
#[cfg(feature = "legacy-frontends")]
pub use yarv::{
    compile_yarv_for_slot, compile_yarv_to_ir, compile_yarv_with_runtime, parse_yarv_text,
    YarvError, YarvIseq, YarvOp,
};
#[cfg(feature = "legacy-frontends")]
pub use zend::{
    compile_zend_with_runtime, parse_zend_text, zend_as_long, zend_bool, zend_long,
    zend_non_numeric_str, zend_null, zend_numeric_str, ZendError, ZendOp, ZendOpArray,
    ZEND_IS_TRUE,
};
