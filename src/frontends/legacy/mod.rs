#[cfg(feature = "cruby-ext")]
pub mod cruby;
pub mod runtime_lifter;
pub mod yarv;
pub mod zend;

use std::sync::OnceLock;

use crate::actor::ActorSystem;
use crate::engine::PaintOutcome;
use crate::hash::{SlotId, SlotKey};
use crate::slab::CoatQuality;
use runtime_lifter::RuntimeCatalog;
use yarv::{compile_yarv_with_runtime, parse_yarv_text};
use zend::{compile_zend_with_runtime, parse_zend_text};

static MRI_CATALOG: OnceLock<RuntimeCatalog> = OnceLock::new();
static ZEND_CATALOG: OnceLock<RuntimeCatalog> = OnceLock::new();

fn mri_catalog() -> Result<&'static RuntimeCatalog, String> {
    if let Some(c) = MRI_CATALOG.get() {
        return Ok(c);
    }
    let built = RuntimeCatalog::mri_builtin().map_err(|e| format!("{e:?}"))?;
    let _ = MRI_CATALOG.set(built);
    Ok(MRI_CATALOG.get().unwrap())
}

fn zend_catalog() -> Result<&'static RuntimeCatalog, String> {
    if let Some(c) = ZEND_CATALOG.get() {
        return Ok(c);
    }
    let built = RuntimeCatalog::zend_builtin().map_err(|e| format!("{e:?}"))?;
    let _ = ZEND_CATALOG.set(built);
    Ok(ZEND_CATALOG.get().unwrap())
}

impl ActorSystem {
    pub fn paint_yarv_actor(
        &self,
        slot_id: SlotId,
        ns: &str,
        yarv_text: &str,
        epoch: u64,
        quality: CoatQuality,
    ) -> Result<PaintOutcome, String> {
        let iseq = parse_yarv_text(yarv_text).map_err(|e| format!("{e:?}"))?;
        let cat = mri_catalog()?;
        let ir = compile_yarv_with_runtime(&iseq, cat).map_err(|e| format!("{e:?}"))?;
        let key = SlotKey::from_parts(ns, yarv_text.as_bytes(), epoch);
        self.paint_actor_ir(slot_id, key, quality, &ir)
            .map_err(|e| e.to_string())
    }

    pub fn paint_zend_actor(
        &self,
        slot_id: SlotId,
        ns: &str,
        zend_text: &str,
        epoch: u64,
        quality: CoatQuality,
    ) -> Result<PaintOutcome, String> {
        let op_array = parse_zend_text(zend_text).map_err(|e| format!("{e:?}"))?;
        let cat = zend_catalog()?;
        let ir = compile_zend_with_runtime(&op_array, cat).map_err(|e| format!("{e:?}"))?;
        let key = SlotKey::from_parts(ns, zend_text.as_bytes(), epoch);
        self.paint_actor_ir(slot_id, key, quality, &ir)
            .map_err(|e| e.to_string())
    }
}
