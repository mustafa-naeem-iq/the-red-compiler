use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use crate::actor::ActorSystem;
use crate::hash::{crc32_ieee, SlotId, SlotKey};
use crate::ir::{Inst, IrFunction};
use crate::slab::{CoatQuality, SlabManifest};
use crate::value::{
    class_shape, intern_shape, intern_symbol, register_class_ancestors, register_class_shape,
    restore_manifest_runtime_state, snapshot_class_ancestors_named, snapshot_shapes,
    snapshot_symbols, RedValue,
};

const PKG_MAGIC: &[u8; 8] = b"REDPKG1\0";
const PKG_VERSION: u32 = 2;

/// Explicit relocation patch entry for portable `Red IR` inside `.red.pkg`.
/// Prevents ambiguity between literal integer constants and symbol/shape/slot IDs.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelocKind {
    /// Rewrite `Inst::CallSlot { slot_id, .. }` to the linked local `SlotId`.
    SlotCall = 1,
    /// Rewrite `Inst::ConstI64 { imm, .. }` to raw `slot_id as i64` (e.g. `spawn`).
    SlotImmRaw = 2,
    /// Rewrite `Inst::ConstI64 { imm, .. }` to Fixnum-tagged `RedValue::from_int(slot_id).0`.
    SlotImmFixnum = 3,
    /// Rewrite `Inst::ConstI64 { imm, .. }` to `RedValue::from_symbol(intern_symbol(target)).0`.
    SymbolImm = 4,
    /// Rewrite `Inst::ConstI64 { imm, .. }` to Fixnum-tagged `shape_id` for class `target`.
    ClassShapeImm = 5,
}

impl RelocKind {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::SlotCall),
            2 => Some(Self::SlotImmRaw),
            3 => Some(Self::SlotImmFixnum),
            4 => Some(Self::SymbolImm),
            5 => Some(Self::ClassShapeImm),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrRelocation {
    pub inst_index: u32,
    pub kind: RelocKind,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PkgFunction {
    pub name: String,
    pub arity: u8,
    pub min_arity: u8,
    pub is_top_level_fn: bool,
    pub ir: IrFunction,
    pub relocations: Vec<IrRelocation>,
}

/// Portable, CPU-independent `.red.pkg` library package carrying name-linked `Red IR`
/// and explicit relocation patch tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedPkg {
    pub name: String,
    pub source_lang: String,
    pub class_ancestors: Vec<(String, Vec<String>)>,
    pub class_fields: Vec<(String, Vec<String>)>,
    pub functions: Vec<PkgFunction>,
}

#[derive(Clone, Debug)]
pub struct LinkedPkgInfo {
    pub name: String,
    pub slot_ids: BTreeMap<String, SlotId>,
    pub exported_fns: BTreeMap<String, (SlotId, u8, u8)>,
    pub exported_class_methods: BTreeMap<(String, String), (SlotId, u8, u8)>,
    pub exported_class_fields: BTreeMap<String, Vec<String>>,
    pub cold_compiled: usize,
    pub warm_hits: usize,
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Option<u8> {
    let v = *buf.get(*pos)?;
    *pos += 1;
    Some(v)
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let v = u32::from_le_bytes(buf.get(*pos..end)?.try_into().ok()?);
    *pos = end;
    Some(v)
}

fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = read_u32(buf, pos)? as usize;
    let end = pos.checked_add(len)?;
    let s = buf.get(*pos..end)?;
    *pos = end;
    Some(s)
}

fn read_str(buf: &[u8], pos: &mut usize) -> Option<String> {
    let b = read_bytes(buf, pos)?;
    std::str::from_utf8(b).ok().map(|s| s.to_string())
}

impl RedPkg {
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        push_str(&mut payload, &self.name);
        push_str(&mut payload, &self.source_lang);

        payload.extend_from_slice(&(self.class_ancestors.len() as u32).to_le_bytes());
        for (cls, ancs) in &self.class_ancestors {
            push_str(&mut payload, cls);
            payload.extend_from_slice(&(ancs.len() as u32).to_le_bytes());
            for a in ancs {
                push_str(&mut payload, a);
            }
        }

        payload.extend_from_slice(&(self.class_fields.len() as u32).to_le_bytes());
        for (cls, fields) in &self.class_fields {
            push_str(&mut payload, cls);
            payload.extend_from_slice(&(fields.len() as u32).to_le_bytes());
            for f in fields {
                push_str(&mut payload, f);
            }
        }

        payload.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());
        for func in &self.functions {
            push_str(&mut payload, &func.name);
            payload.push(func.arity);
            payload.push(func.min_arity);
            payload.push(u8::from(func.is_top_level_fn));
            let ir_bytes = func.ir.encode();
            payload.extend_from_slice(&(ir_bytes.len() as u32).to_le_bytes());
            payload.extend_from_slice(&ir_bytes);
            payload.extend_from_slice(&(func.relocations.len() as u32).to_le_bytes());
            for r in &func.relocations {
                payload.extend_from_slice(&r.inst_index.to_le_bytes());
                payload.push(r.kind as u8);
                push_str(&mut payload, &r.target);
            }
        }

        let mut out = Vec::with_capacity(16 + payload.len() + 4);
        out.extend_from_slice(PKG_MAGIC);
        out.extend_from_slice(&PKG_VERSION.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        let crc = crc32_ieee(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < 20 || &buf[0..8] != PKG_MAGIC {
            return None;
        }
        let version = u32::from_le_bytes(buf[8..12].try_into().ok()?);
        if version != PKG_VERSION {
            return None;
        }
        let payload_len = u32::from_le_bytes(buf[12..16].try_into().ok()?) as usize;
        let payload_end = 16usize.checked_add(payload_len)?;
        let total_len = payload_end.checked_add(4)?;
        if buf.len() != total_len {
            return None;
        }
        let expected_crc = u32::from_le_bytes(buf[payload_end..total_len].try_into().ok()?);
        if crc32_ieee(&buf[0..payload_end]) != expected_crc {
            return None;
        }

        let payload = &buf[16..payload_end];
        let mut pos = 0usize;
        let name = read_str(payload, &mut pos)?;
        let source_lang = read_str(payload, &mut pos)?;

        let anc_count = read_u32(payload, &mut pos)? as usize;
        let mut class_ancestors = Vec::with_capacity(anc_count);
        for _ in 0..anc_count {
            let cls = read_str(payload, &mut pos)?;
            let ac = read_u32(payload, &mut pos)? as usize;
            let mut ancs = Vec::with_capacity(ac);
            for _ in 0..ac {
                ancs.push(read_str(payload, &mut pos)?);
            }
            class_ancestors.push((cls, ancs));
        }

        let cf_count = read_u32(payload, &mut pos)? as usize;
        let mut class_fields = Vec::with_capacity(cf_count);
        for _ in 0..cf_count {
            let cls = read_str(payload, &mut pos)?;
            let fc = read_u32(payload, &mut pos)? as usize;
            let mut fields = Vec::with_capacity(fc);
            for _ in 0..fc {
                fields.push(read_str(payload, &mut pos)?);
            }
            class_fields.push((cls, fields));
        }

        let fn_count = read_u32(payload, &mut pos)? as usize;
        let mut functions = Vec::with_capacity(fn_count);
        for _ in 0..fn_count {
            let fname = read_str(payload, &mut pos)?;
            let arity = read_u8(payload, &mut pos)?;
            let min_arity = read_u8(payload, &mut pos)?;
            let is_top_level_fn = read_u8(payload, &mut pos)? != 0;
            let ir_bytes = read_bytes(payload, &mut pos)?;
            let ir = IrFunction::decode(ir_bytes)?;
            let rcount = read_u32(payload, &mut pos)? as usize;
            let mut relocations = Vec::with_capacity(rcount);
            for _ in 0..rcount {
                let inst_index = read_u32(payload, &mut pos)?;
                let kind = RelocKind::from_u8(read_u8(payload, &mut pos)?)?;
                let target = read_str(payload, &mut pos)?;
                relocations.push(IrRelocation {
                    inst_index,
                    kind,
                    target,
                });
            }
            functions.push(PkgFunction {
                name: fname,
                arity,
                min_arity,
                is_top_level_fn,
                ir,
                relocations,
            });
        }

        if pos != payload.len() {
            return None;
        }
        Some(Self {
            name,
            source_lang,
            class_ancestors,
            class_fields,
            functions,
        })
    }

    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        fs::write(path, self.encode())
    }

    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        Self::decode(&bytes).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid or corrupted .red.pkg file",
            )
        })
    }
}

/// Applies explicit relocation patches to a cloned `IrFunction`, rewriting symbolic
/// references to local runtime `SlotId`, `SymbolId`, and `ShapeId` values.
pub fn apply_relocations(
    ir: &mut IrFunction,
    relocs: &[IrRelocation],
    resolve_slot: &dyn Fn(&str) -> Option<SlotId>,
    resolve_shape: &dyn Fn(&str) -> Option<u32>,
) -> Result<(), String> {
    for r in relocs {
        let inst = ir
            .insts
            .get_mut(r.inst_index as usize)
            .ok_or_else(|| format!("relocation inst_index {} out of bounds", r.inst_index))?;
        match (r.kind, inst) {
            (RelocKind::SlotCall, Inst::CallSlot { slot_id, .. }) => {
                *slot_id = resolve_slot(&r.target)
                    .ok_or_else(|| format!("unresolved SlotCall target '{}'", r.target))?;
            }
            (RelocKind::SlotImmRaw, Inst::ConstI64 { imm, .. }) => {
                let sid = resolve_slot(&r.target)
                    .ok_or_else(|| format!("unresolved SlotImmRaw target '{}'", r.target))?;
                *imm = sid as i64;
            }
            (RelocKind::SlotImmFixnum, Inst::ConstI64 { imm, .. }) => {
                let sid = resolve_slot(&r.target)
                    .ok_or_else(|| format!("unresolved SlotImmFixnum target '{}'", r.target))?;
                *imm = RedValue::from_int(sid as i64).0;
            }
            (RelocKind::SymbolImm, Inst::ConstI64 { imm, .. }) => {
                *imm = RedValue::from_symbol(intern_symbol(&r.target)).0;
            }
            (RelocKind::ClassShapeImm, Inst::ConstI64 { imm, .. }) => {
                let shape_id = resolve_shape(&r.target)
                    .ok_or_else(|| format!("unresolved ClassShapeImm target '{}'", r.target))?;
                *imm = RedValue::from_int(shape_id as i64).0;
            }
            (kind, actual) => {
                return Err(format!(
                    "relocation kind {kind:?} at inst {} mismatched {:?}",
                    r.inst_index, actual
                ));
            }
        }
    }
    Ok(())
}

/// Name-based linker: loads a portable `.red.pkg` into `sys` with collision-free
/// persistent `SlotId` allocation, append-only class shapes, per-function `SlotKey`
/// diffing, and transitive `rev_deps` invalidation for live hot-swap updates.
pub fn link_and_load_pkg(
    sys: &ActorSystem,
    pkg: &RedPkg,
    quality: CoatQuality,
) -> Result<LinkedPkgInfo, String> {
    let prev_manifest = sys.manifest();
    if let Some(m) = &prev_manifest {
        let _ = restore_manifest_runtime_state(&m.symbols, &m.shapes, &m.class_ancestors);
    }
    let mut slot_map = prev_manifest
        .as_ref()
        .map(|m| m.slot_map.clone())
        .unwrap_or_default();
    let mut next_slot_id = prev_manifest.as_ref().map(|m| m.next_slot_id).unwrap_or(0);
    for &sid in slot_map.values() {
        if sid >= next_slot_id {
            next_slot_id = sid.saturating_add(1);
        }
    }
    let mut class_fields = prev_manifest
        .as_ref()
        .map(|m| m.class_fields.clone())
        .unwrap_or_default();

    // Register class ancestors and append-only field layouts.
    for (cls, ancs) in &pkg.class_ancestors {
        let cls_sym = intern_symbol(cls);
        let anc_syms: Vec<u32> = ancs.iter().map(|a| intern_symbol(a)).collect();
        register_class_ancestors(cls_sym, anc_syms);
    }
    for (cls, fields) in &pkg.class_fields {
        let merged = if let Some(prev) = class_fields.get(cls) {
            let mut m = prev.clone();
            let mut seen: HashSet<String> = m.iter().cloned().collect();
            for f in fields {
                if seen.insert(f.clone()) {
                    m.push(f.clone());
                }
            }
            m
        } else {
            fields.clone()
        };
        let field_syms: Vec<u32> = merged.iter().map(|f| intern_symbol(f)).collect();
        let shape_id = intern_shape(&field_syms);
        register_class_shape(intern_symbol(cls), shape_id);
        class_fields.insert(cls.clone(), merged);
    }

    // Allocate collision-free persistent SlotIds for every function in this package.
    let mut pkg_slots = BTreeMap::new();
    let mut exported_fns = BTreeMap::new();
    let mut exported_class_methods = BTreeMap::new();
    let mut exported_class_fields = BTreeMap::new();
    for (cls, _) in &pkg.class_fields {
        if let Some(merged) = class_fields.get(cls) {
            exported_class_fields.insert(cls.clone(), merged.clone());
        }
    }
    for func in &pkg.functions {
        let sid = if let Some(&existing) = slot_map.get(&func.name) {
            existing
        } else {
            let id = next_slot_id;
            next_slot_id = next_slot_id.saturating_add(1);
            slot_map.insert(func.name.clone(), id);
            id
        };
        pkg_slots.insert(func.name.clone(), sid);
        if func.is_top_level_fn {
            exported_fns.insert(func.name.clone(), (sid, func.arity, func.min_arity));
        } else if let Some((cls, method)) = func.name.split_once('#') {
            if !method.starts_with("__super_") {
                exported_class_methods.insert(
                    (cls.to_string(), method.to_string()),
                    (sid, func.arity, func.min_arity),
                );
            }
        }
    }

    // Phase 1: relocate IR and compute per-function SlotKeys.
    struct RelocatedFn<'a> {
        name: &'a str,
        slot_id: SlotId,
        key: SlotKey,
        ir: IrFunction,
        changed: bool,
        needs_paint: bool,
    }
    let resolve_slot = |target: &str| -> Option<SlotId> { slot_map.get(target).copied() };
    let resolve_shape = |target: &str| -> Option<u32> { class_shape(intern_symbol(target)) };
    let mut prepared = Vec::with_capacity(pkg.functions.len());
    for func in &pkg.functions {
        let mut ir = func.ir.clone();
        apply_relocations(&mut ir, &func.relocations, &resolve_slot, &resolve_shape)?;
        let slot_id = pkg_slots[&func.name];
        let ns = format!("pkg:{}::{}", pkg.source_lang, func.name);
        let key = SlotKey::from_parts(&ns, &ir.fingerprint(), 1);
        let key_match = sys.matches_active_key(slot_id, key);
        let changed = sys.quality(slot_id) != CoatQuality::Dry && !key_match;
        let needs_paint = !key_match || sys.quality(slot_id) < quality;
        prepared.push(RelocatedFn {
            name: &func.name,
            slot_id,
            key,
            ir,
            changed,
            needs_paint,
        });
    }

    // Phase 2: gather transitive reverse-inlining dependents read-only so active
    // package functions stay live in `DispatchTable` during recompilation.
    // External callers outside this package are invalidated so their host reload repaints them.
    let prepared_ids: HashSet<SlotId> = prepared.iter().map(|p| p.slot_id).collect();
    let mut invalidated_set = HashSet::new();
    for f in &prepared {
        if f.changed {
            invalidated_set.extend(sys.transitive_rev_deps(f.slot_id));
        }
    }
    for &id in &invalidated_set {
        if !prepared_ids.contains(&id) {
            sys.invalidate_slot(id)
                .map_err(|e| format!("invalidate failed for external slot {id}: {e}"))?;
        }
    }

    // Phase 3: paint changed/new slots first, then force-repaint unchanged package callers.
    let mut cold_compiled = 0usize;
    let mut warm_hits = 0usize;
    let mut pending = Vec::new();
    for f in &prepared {
        if !f.needs_paint && !invalidated_set.contains(&f.slot_id) {
            warm_hits += 1;
            continue;
        }
        if f.needs_paint {
            sys.paint_actor_ir(f.slot_id, f.key, quality, &f.ir)
                .map_err(|e| format!("paint failed for {}: {e}", f.name))?;
            cold_compiled += 1;
        } else {
            pending.push(f);
        }
    }
    for f in pending {
        sys.repaint_actor_ir(f.slot_id, f.key, quality, &f.ir)
            .map_err(|e| format!("repaint failed for {}: {e}", f.name))?;
        cold_compiled += 1;
    }

    // Phase 4: update manifest WITHOUT adding `.red.pkg` to `manifest.files`
    // (so `--watch` ignores immutable packages).
    let prev_files = prev_manifest
        .as_ref()
        .map(|m| m.files.clone())
        .unwrap_or_default();
    let prev_entry = prev_manifest.as_ref().map(|m| m.entry_slot).unwrap_or(0);
    let prev_slot_names = prev_manifest
        .as_ref()
        .map(|m| m.slot_names.clone())
        .unwrap_or_default();
    let prev_dispatch_entries = prev_manifest
        .as_ref()
        .map(|m| m.dispatch_entries.clone())
        .unwrap_or_default();
    let prev_slot_debug_entries = prev_manifest
        .as_ref()
        .map(|m| m.slot_debug_entries.clone())
        .unwrap_or_default();
    let new_manifest = SlabManifest {
        files: prev_files,
        symbols: snapshot_symbols(),
        shapes: snapshot_shapes(),
        class_ancestors: snapshot_class_ancestors_named(),
        class_fields,
        slot_map,
        next_slot_id,
        entry_slot: prev_entry,
        slot_names: prev_slot_names,
        dispatch_entries: prev_dispatch_entries,
        slot_debug_entries: prev_slot_debug_entries,
    };
    if prev_manifest.as_ref() != Some(&new_manifest) {
        sys.set_manifest(&new_manifest)
            .map_err(|e| format!("failed to persist manifest: {e}"))?;
    }

    Ok(LinkedPkgInfo {
        name: pkg.name.clone(),
        slot_ids: pkg_slots,
        exported_fns,
        exported_class_methods,
        exported_class_fields,
        cold_compiled,
        warm_hits,
    })
}
