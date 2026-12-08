pub mod arena;
pub mod codegen;
#[cfg(feature = "cruby-ext")]
pub mod cruby;
pub mod dispatch;
pub mod engine;
pub mod hash;
pub mod ir;
pub mod opt;
pub mod slab;
mod sys;
pub mod yarv;

pub use dispatch::{SlotFn, VmContext};
pub use engine::{CodeKvEngine, CompactionStats, PaintOutcome};
pub use hash::{SlotId, SlotKey};
pub use ir::{Inst, IrBuilder, IrError, IrFunction, LabelId, VReg};
pub use opt::OptResult;
pub use slab::CoatQuality;
pub use yarv::{compile_yarv_to_ir, parse_yarv_text, YarvError, YarvIseq, YarvOp};
