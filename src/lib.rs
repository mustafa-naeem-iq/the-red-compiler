pub mod actor;
pub mod arena;
pub mod codegen;
#[cfg(feature = "cruby-ext")]
pub mod cruby;
pub mod dispatch;
pub mod engine;
pub mod hash;
pub mod ir;
pub mod opt;
pub mod runtime_lifter;
pub mod slab;
mod sys;
pub mod yarv;
pub mod zend;

pub use actor::{
    ActorId, ActorMessage, ActorMetrics, ActorStatus, ActorSystem, ExitReason, SupervisorPolicy,
    ACTOR_ABORT_SENTINEL, ACTOR_HELPER_CRASH, ACTOR_HELPER_HEAP_ALLOC, ACTOR_HELPER_HEAP_LOAD,
    ACTOR_HELPER_HEAP_STORE, ACTOR_HELPER_MRI_TO_ZEND, ACTOR_HELPER_SELF_PID, ACTOR_HELPER_SEND,
    ACTOR_HELPER_SPAWN, ACTOR_HELPER_ZEND_TO_MRI,
};
pub use dispatch::{SlotFn, VmContext};
pub use engine::{CodeKvEngine, CompactionStats, PaintOutcome};
pub use hash::{SlotId, SlotKey};
pub use ir::{Inst, IrBuilder, IrError, IrFunction, LabelId, SelectCond, VReg};
pub use opt::OptResult;
pub use runtime_lifter::{compile_c_to_llvm_ir, LifterError, RuntimeCatalog};
pub use slab::CoatQuality;
pub use yarv::{
    compile_yarv_for_slot, compile_yarv_to_ir, compile_yarv_with_runtime, parse_yarv_text,
    YarvError, YarvIseq, YarvOp,
};
pub use zend::{
    compile_zend_with_runtime, parse_zend_text, zend_as_long, zend_bool, zend_long,
    zend_non_numeric_str, zend_null, zend_numeric_str, ZendError, ZendOp, ZendOpArray,
    ZEND_IS_TRUE,
};
