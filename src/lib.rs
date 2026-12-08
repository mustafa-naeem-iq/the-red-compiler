pub mod arena;
pub mod codegen;
pub mod dispatch;
pub mod engine;
pub mod hash;
pub mod ir;
pub mod opt;
pub mod slab;
mod sys;

pub use dispatch::{SlotFn, VmContext};
pub use engine::{CodeKvEngine, PaintOutcome};
pub use hash::{SlotId, SlotKey};
pub use ir::{Inst, IrBuilder, IrError, IrFunction, LabelId, VReg};
pub use opt::OptResult;
pub use slab::CoatQuality;
