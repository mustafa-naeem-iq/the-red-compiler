use std::fs;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::actor::{ActorId, ActorStatus, ActorSystem, DispatchTarget, ExitReason, SlotDebugInfo};
use crate::diagnostics::{Diagnostic, SourceMap, SourceSpan};
use crate::hash::{SlotId, SlotKey};
use crate::ir::{Inst, IrFunction};
use crate::pkg::{IrRelocation, PkgFunction, RedPkg, RelocKind, link_and_load_pkg};
use crate::slab::{
    CoatQuality, ManifestDispatchEntry, ManifestFileEntry, ManifestSlotDebugEntry, SlabManifest,
};
use crate::value::{
    DetachedValue, RED_NIL, intern_shape, intern_symbol, register_class_ancestors,
    register_class_shape, restore_manifest_runtime_state, snapshot_class_ancestors_named,
    snapshot_shapes, snapshot_symbols, symbol_name,
};

use super::analysis::{
    ClosurePlan, assign_and_analyze_closures, build_slot_layout, compute_known_int_locals,
    compute_program_salt, resolve_program_classes,
};
use super::ast::FnDef;
use super::coro::{collect_all_locals_in_stmts, hoist_program_receives, stmts_contain_receive};
use super::lexer::{RubyFrontendError, tokenize};
use super::lower::{
    FnLowerer, lower_closure_slot, lower_closure_slot_with_relocs, lower_function,
    lower_function_with_relocs,
};
use super::parser::Parser;

#[derive(Clone, Debug)]
pub struct LoadedRubyProgram {
    pub entry_slot: SlotId,
    pub slot_names: Vec<String>,
    pub slot_ids: BTreeMap<String, SlotId>,
    pub cold_compiled: usize,
    pub warm_hits: usize,
}

enum SlotSource<'a> {
    Fn(&'a FnDef, Option<&'a str>),
    TopLevel,
    Closure(&'a ClosurePlan),
}

fn file_mtime_ns_and_size(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Some((mtime_ns, meta.len()))
}

fn manifest_matches_disk(
    sys: &ActorSystem,
    entry_path: &Path,
    manifest: &SlabManifest,
    quality: CoatQuality,
) -> bool {
    if manifest.files.is_empty() || manifest.slot_names.is_empty() {
        return false;
    }
    let Ok(canon_entry) = fs::canonicalize(entry_path) else {
        return false;
    };
    let entry_str = canon_entry.to_string_lossy();
    if !manifest.files.iter().any(|f| f.path == entry_str.as_ref()) {
        return false;
    }
    for f in &manifest.files {
        let Some((mtime_ns, size)) = file_mtime_ns_and_size(Path::new(&f.path)) else {
            return false;
        };
        if mtime_ns != f.mtime_ns || size != f.size {
            return false;
        }
    }
    for name in &manifest.slot_names {
        let Some(&sid) = manifest.slot_map.get(name) else {
            return false;
        };
        if sys.quality(sid) < quality {
            return false;
        }
    }
    if !restore_manifest_runtime_state(
        &manifest.symbols,
        &manifest.shapes,
        &manifest.class_ancestors,
    ) {
        return false;
    }
    for (cls_name, fields) in &manifest.class_fields {
        let field_syms: Vec<u32> = fields.iter().map(|f| intern_symbol(f)).collect();
        let shape_id = intern_shape(&field_syms);
        register_class_shape(intern_symbol(cls_name), shape_id);
    }
    restore_manifest_dispatch_and_debug(sys, manifest);
    true
}

fn restore_manifest_dispatch_and_debug(sys: &ActorSystem, manifest: &SlabManifest) {
    let mut table: HashMap<(u32, u32), DispatchTarget> =
        HashMap::with_capacity(manifest.dispatch_entries.len());
    for d in &manifest.dispatch_entries {
        let cls_sym = intern_symbol(&d.class_name);
        let m_sym = intern_symbol(&d.method_name);
        let kw_syms: Vec<u32> = d.kw_params.iter().map(|k| intern_symbol(k)).collect();
        table.insert(
            (cls_sym, m_sym),
            DispatchTarget {
                slot: d.slot,
                num_params: d.num_params,
                has_rest: d.has_rest,
                kw_param_syms: kw_syms,
                has_kw_rest: d.has_kw_rest,
            },
        );
    }
    sys.set_method_dispatch_table(table);

    let mut dbg: HashMap<SlotId, SlotDebugInfo> =
        HashMap::with_capacity(manifest.slot_debug_entries.len());
    for sd in &manifest.slot_debug_entries {
        dbg.insert(
            sd.slot,
            SlotDebugInfo {
                file: sd.file.clone(),
                name: sd.name.clone(),
                def_line: sd.def_line as usize,
                source_lines: Vec::new(),
            },
        );
    }
    sys.set_slot_debug_info(dbg);
}

fn parse_line_col_prefix(msg: &str) -> (Option<usize>, Option<usize>) {
    let Some(rest) = msg.strip_prefix("line ") else {
        return (None, None);
    };
    let mut line_digits = 0usize;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            line_digits += ch.len_utf8();
        } else {
            break;
        }
    }
    if line_digits == 0 {
        return (None, None);
    }
    let line = rest[..line_digits].parse::<usize>().ok();
    let after_line = &rest[line_digits..];
    let col = if let Some(cr) = after_line.strip_prefix(": col ") {
        let mut cd = 0usize;
        for ch in cr.chars() {
            if ch.is_ascii_digit() {
                cd += ch.len_utf8();
            } else {
                break;
            }
        }
        if cd > 0 {
            cr[..cd].parse::<usize>().ok()
        } else {
            None
        }
    } else {
        None
    };
    (line, col)
}

fn extract_quoted_needle(msg: &str) -> Option<String> {
    if let Some(idx) = msg.find("'.") {
        let rest = &msg[idx + 1..];
        if let Some(end) = rest.find('\'') {
            return Some(rest[..end].to_string());
        }
    }
    if let Some(idx) = msg.find("unexpected character '") {
        let rest = &msg[idx + "unexpected character '".len()..];
        if let Some(ch) = rest.chars().next() {
            return Some(ch.to_string());
        }
    }
    if let Some(idx) = msg.find("undefined method or function '") {
        let rest = &msg[idx + "undefined method or function '".len()..];
        if let Some(end) = rest.find('\'') {
            return Some(rest[..end].to_string());
        }
    }
    None
}

fn find_needle_in_source_map(
    sm: &SourceMap,
    needle: &str,
    start_line: usize,
) -> Option<(usize, usize, usize)> {
    let start = start_line.max(1);
    for concat_line in start..=sm.len() {
        let Some((_f, _ol, text)) = sm.lookup(concat_line) else {
            continue;
        };
        if text.trim_start().starts_with('#') {
            continue;
        }
        if let Some(byte_pos) = text.find(needle) {
            let col = text[..byte_pos].chars().count() + 1;
            let len = needle.chars().count().max(1);
            return Some((concat_line, col, len));
        }
    }
    if start > 1 {
        for concat_line in 1..start {
            let Some((_f, _ol, text)) = sm.lookup(concat_line) else {
                continue;
            };
            if text.trim_start().starts_with('#') {
                continue;
            }
            if let Some(byte_pos) = text.find(needle) {
                let col = text[..byte_pos].chars().count() + 1;
                let len = needle.chars().count().max(1);
                return Some((concat_line, col, len));
            }
        }
    }
    None
}

fn upgrade_compile_error(
    err: RubyFrontendError,
    sm: &SourceMap,
    hint_start_line: usize,
) -> RubyFrontendError {
    if err.message.starts_with("error[") || err.message.contains("\x1b[1;31merror[") {
        return err;
    }
    let msg = err.message;
    let (code, help) = if msg.contains("unexpected character")
        || msg.contains("unterminated heredoc")
        || msg.contains("unterminated string")
    {
        ("E0001", Some("check for invalid syntax characters or unclosed literals"))
    } else if msg.contains("expected ") || msg.contains("unexpected token") {
        ("E0002", Some("verify matching delimiters (`end`, `)`, `]`, `|`) and statement syntax"))
    } else if msg.contains("cannot resolve method")
        || msg.contains("undefined method")
        || msg.contains("wrong number of arguments")
        || msg.contains("arity")
    {
        ("E0101", Some("define this method or check the receiver type/arity"))
    } else {
        ("E0102", None)
    };

    let (parsed_line, parsed_col) = parse_line_col_prefix(&msg);
    let needle = extract_quoted_needle(&msg);

    let (concat_line, col, len) = if let Some(ln) = parsed_line {
        let mut c = parsed_col.unwrap_or(1);
        let mut l = 1usize;
        if let Some((_, _, text)) = sm.lookup(ln) {
            if parsed_col.is_none() {
                if let Some(ref nd) = needle {
                    if let Some(bp) = text.find(nd.as_str()) {
                        c = text[..bp].chars().count() + 1;
                        l = nd.chars().count().max(1);
                    }
                } else {
                    c = text.chars().take_while(|ch| ch.is_whitespace()).count() + 1;
                }
            } else if let Some(ref nd) = needle {
                l = nd.chars().count().max(1);
            }
        }
        (Some(ln), c, l)
    } else if let Some(ref nd) = needle {
        if let Some((ln, c, l)) = find_needle_in_source_map(sm, nd, hint_start_line) {
            (Some(ln), c, l)
        } else {
            (None, 1, 1)
        }
    } else if hint_start_line > 0 {
        (Some(hint_start_line), 1, 1)
    } else {
        (None, 1, 1)
    };

    let mut diag = Diagnostic::new(code, msg.clone());
    if let Some(ln) = concat_line {
        if let Some((file, orig_line, text)) = sm.lookup(ln) {
            diag = diag
                .with_span(SourceSpan {
                    file: file.to_string(),
                    line: orig_line,
                    col,
                    len,
                })
                .with_source_line(text.to_string());
            if code == "E0101" {
                diag = diag.with_label("not resolved on this receiver");
            } else if code == "E0001" {
                diag = diag.with_label("invalid token");
            }
        }
    }
    if let Some(h) = help {
        diag = diag.with_help(h);
    }
    RubyFrontendError::new(diag.render())
}

fn load_ruby_program_with_files(
    sys: &ActorSystem,
    source: &str,
    quality: CoatQuality,
    files: Vec<ManifestFileEntry>,
    source_map: &SourceMap,
    external_fns: &BTreeMap<String, (SlotId, u8, u8)>,
    external_class_methods: &BTreeMap<(String, String), (SlotId, u8, u8)>,
    external_class_fields: &BTreeMap<String, Vec<String>>,
) -> Result<LoadedRubyProgram, RubyFrontendError> {
    let prev_manifest = sys.manifest();
    // Best-effort pin of previously interned symbols/shapes so unrelated edits
    // append new symbols at the end instead of shifting existing IDs.
    if let Some(m) = &prev_manifest {
        let _ = restore_manifest_runtime_state(&m.symbols, &m.shapes, &m.class_ancestors);
    }
    let prev_slot_map = prev_manifest
        .as_ref()
        .map(|m| m.slot_map.clone())
        .unwrap_or_default();
    let prev_next_slot = prev_manifest.as_ref().map(|m| m.next_slot_id).unwrap_or(0);
    let prev_class_fields = prev_manifest
        .as_ref()
        .map(|m| m.class_fields.clone())
        .unwrap_or_default();

    let tokens = tokenize(source).map_err(|e| upgrade_compile_error(e, source_map, 1))?;
    let mut parser = Parser::new(tokens);
    let mut prog = parser
        .parse_program()
        .map_err(|e| upgrade_compile_error(e, source_map, 1))?;
    let class_ancestors = resolve_program_classes(&mut prog)
        .map_err(|e| upgrade_compile_error(e, source_map, 1))?;
    for (cls, ancs) in &class_ancestors {
        let cls_sym = intern_symbol(cls);
        let anc_syms: Vec<u32> = ancs.iter().map(|a| intern_symbol(a)).collect();
        register_class_ancestors(cls_sym, anc_syms);
    }
    hoist_program_receives(&mut prog);
    let analysis = assign_and_analyze_closures(&mut prog);
    let layout = build_slot_layout(
        &prog,
        analysis,
        class_ancestors,
        &prev_slot_map,
        prev_next_slot,
        &prev_class_fields,
        external_fns,
        external_class_methods,
        external_class_fields,
    )?;
    let _ = compute_program_salt(&prog, &layout.class_shapes, &layout.class_ancestors);

    let mut slot_defs: Vec<(SlotId, &str, SlotSource<'_>)> =
        Vec::with_capacity(layout.slot_names.len());
    let mut idx = 0usize;
    for c in &prog.classes {
        for m in &c.methods {
            slot_defs.push((
                layout.slot_ids[idx],
                &layout.slot_names[idx],
                SlotSource::Fn(m, Some(&c.name)),
            ));
            idx += 1;
        }
    }
    for md in &prog.modules {
        for m in &md.methods {
            if !m.name.starts_with("self.") {
                continue;
            }
            slot_defs.push((
                layout.slot_ids[idx],
                &layout.slot_names[idx],
                SlotSource::Fn(m, Some(&md.name)),
            ));
            idx += 1;
        }
    }
    for f in &prog.functions {
        slot_defs.push((
            layout.slot_ids[idx],
            &layout.slot_names[idx],
            SlotSource::Fn(f, None),
        ));
        idx += 1;
    }
    if !prog.top_level.is_empty() {
        slot_defs.push((
            layout.slot_ids[idx],
            &layout.slot_names[idx],
            SlotSource::TopLevel,
        ));
        idx += 1;
    }
    for c in &layout.closures {
        slot_defs.push((
            layout.slot_ids[idx],
            &layout.slot_names[idx],
            SlotSource::Closure(c),
        ));
        idx += 1;
    }

    // Phase 1: lower each slot to Red IR and compute per-function SlotKey.
    struct LoweredSlot<'a> {
        slot_id: SlotId,
        slot_name: &'a str,
        key: SlotKey,
        ir: IrFunction,
        changed: bool,
        needs_paint: bool,
    }
    let mut lowered = Vec::with_capacity(slot_defs.len());
    for (slot_id, slot_name, src) in &slot_defs {
        let ir = match src {
            SlotSource::Fn(def, maybe_class) => lower_function(&layout, def, *maybe_class)
                .map_err(|e| upgrade_compile_error(e, source_map, def.def_line))?,
            SlotSource::TopLevel => {
                let mut lowerer = FnLowerer::new(&layout, None);
                if stmts_contain_receive(&prog.top_level) {
                    let mut all_set = BTreeSet::new();
                    collect_all_locals_in_stmts(&prog.top_level, &mut all_set);
                    lowerer.begin_coroutine(all_set.into_iter().collect());
                }
                let _ = lowerer.b.param(0);
                let _ = lowerer.b.param(1);
                lowerer.prebox_locals(&layout.top_boxed);
                if !lowerer.coro_enabled {
                    lowerer.known_ints = compute_known_int_locals(
                        &prog.top_level,
                        &[],
                        &[],
                        None,
                        &layout.top_boxed,
                    );
                }
                lowerer
                    .finish(&prog.top_level)
                    .map_err(|e| upgrade_compile_error(e, source_map, 1))?
            }
            SlotSource::Closure(plan) => lower_closure_slot(&layout, plan)
                .map_err(|e| upgrade_compile_error(e, source_map, 1))?,
        };
        let fp = ir.fingerprint();
        let ns = format!("ruby_standalone::{slot_name}");
        let key = SlotKey::from_parts(&ns, &fp, 1);
        let key_match = sys.matches_active_key(*slot_id, key);
        let changed = sys.quality(*slot_id) != CoatQuality::Dry && !key_match;
        let needs_paint = !key_match || sys.quality(*slot_id) < quality;
        lowered.push(LoweredSlot {
            slot_id: *slot_id,
            slot_name,
            key,
            ir,
            changed,
            needs_paint,
        });
    }

    // Phase 2: only reset removed slots to the interpreter; for modified live slots,
    // gather transitive reverse-inlining dependents read-only so old native code stays
    // active in `DispatchTable` throughout recompilation (zero-gap atomic hot-swap).
    let active_names: HashSet<&str> = layout.slot_names.iter().map(|s| s.as_str()).collect();
    let mut invalidated_set: HashSet<SlotId> = HashSet::new();
    if let Some(m) = &prev_manifest {
        for old_name in &m.slot_names {
            if !active_names.contains(old_name.as_str()) {
                if let Some(&old_sid) = m.slot_map.get(old_name) {
                    if let Ok(list) = sys.invalidate_slot(old_sid) {
                        invalidated_set.extend(list);
                    }
                }
            }
        }
    }
    for s in &lowered {
        if s.changed {
            invalidated_set.extend(sys.transitive_rev_deps(s.slot_id));
        }
    }

    // Phase 3: paint changed/new slots first (updating ir_templates and atomically
    // swapping DispatchTable old_native_ptr -> new_native_ptr), then force-repaint
    // unchanged callers whose inlined callees changed.
    let mut cold_compiled = 0usize;
    let mut warm_hits = 0usize;
    let mut pending_callers: Vec<&LoweredSlot<'_>> = Vec::new();
    for s in &lowered {
        let is_dirty = s.needs_paint || invalidated_set.contains(&s.slot_id);
        if !is_dirty {
            warm_hits += 1;
            continue;
        }
        if s.needs_paint {
            sys.paint_actor_ir(s.slot_id, s.key, quality, &s.ir)
                .map_err(|e| {
                    RubyFrontendError::new(format!("paint failed for {}: {e}", s.slot_name))
                })?;
            cold_compiled += 1;
        } else {
            pending_callers.push(s);
        }
    }
    for s in pending_callers {
        sys.repaint_actor_ir(s.slot_id, s.key, quality, &s.ir)
            .map_err(|e| {
                RubyFrontendError::new(format!("repaint failed for {}: {e}", s.slot_name))
            })?;
        cold_compiled += 1;
    }

    // Phase 4: populate O(1) dynamic dispatch table + per-slot debug metadata on runtime
    // and persist SlabManifest when changed or absent (zero write on pure warm boot).
    let mut dispatch_table: HashMap<(u32, u32), DispatchTarget> = HashMap::new();
    let mut dispatch_entries: Vec<ManifestDispatchEntry> = Vec::new();
    for (mname, cands) in &layout.method_dispatch {
        let m_sym = intern_symbol(mname);
        for &(cid, ref sig) in cands {
            let kw_syms: Vec<u32> = sig.kw_params.iter().map(|kp| intern_symbol(&kp.name)).collect();
            let kw_names: Vec<String> = sig.kw_params.iter().map(|kp| kp.name.clone()).collect();
            dispatch_table.insert(
                (cid, m_sym),
                DispatchTarget {
                    slot: sig.slot,
                    num_params: sig.params.len() as u16,
                    has_rest: sig.has_rest,
                    kw_param_syms: kw_syms,
                    has_kw_rest: sig.has_kw_rest,
                },
            );
            let cls_name = symbol_name(cid).unwrap_or_else(|| "Object".to_string());
            dispatch_entries.push(ManifestDispatchEntry {
                class_name: cls_name,
                method_name: mname.clone(),
                slot: sig.slot,
                num_params: sig.params.len() as u16,
                has_rest: sig.has_rest,
                kw_params: kw_names,
                has_kw_rest: sig.has_kw_rest,
            });
        }
    }
    dispatch_entries.sort_by(|a, b| {
        a.class_name
            .cmp(&b.class_name)
            .then_with(|| a.method_name.cmp(&b.method_name))
    });
    sys.set_method_dispatch_table(dispatch_table);

    let default_file = files
        .first()
        .map(|f| f.path.clone())
        .or_else(|| source_map.lookup(1).map(|(f, _, _)| f.to_string()))
        .unwrap_or_else(|| "<source>".to_string());
    let mut slot_debug_map: HashMap<SlotId, SlotDebugInfo> = HashMap::with_capacity(slot_defs.len());
    let mut slot_debug_entries: Vec<ManifestSlotDebugEntry> = Vec::with_capacity(slot_defs.len());
    for (slot_id, slot_name, src) in &slot_defs {
        let (name, file, def_line) = match src {
            SlotSource::Fn(def, Some(cls)) => {
                let (f, ln) = source_map
                    .lookup(def.def_line)
                    .map(|(f, l, _)| (f.to_string(), l))
                    .unwrap_or_else(|| (default_file.clone(), def.def_line));
                (format!("{cls}#{}", def.name), f, ln)
            }
            SlotSource::Fn(def, None) => {
                let (f, ln) = source_map
                    .lookup(def.def_line)
                    .map(|(f, l, _)| (f.to_string(), l))
                    .unwrap_or_else(|| (default_file.clone(), def.def_line));
                (def.name.clone(), f, ln)
            }
            SlotSource::TopLevel => ("<main>".to_string(), default_file.clone(), 1usize),
            SlotSource::Closure(_) => (format!("<block:{slot_name}>"), default_file.clone(), 1usize),
        };
        slot_debug_map.insert(
            *slot_id,
            SlotDebugInfo {
                file: file.clone(),
                name: name.clone(),
                def_line,
                source_lines: Vec::new(),
            },
        );
        slot_debug_entries.push(ManifestSlotDebugEntry {
            slot: *slot_id,
            file,
            name,
            def_line: def_line as u32,
        });
    }
    sys.set_slot_debug_info(slot_debug_map);

    // Preserve any pre-linked `.red.pkg` function entries inside `slot_map` / `next_slot_id`.
    let active_slot_ids: BTreeMap<String, SlotId> = layout
        .slot_names
        .iter()
        .zip(layout.slot_ids.iter())
        .map(|(n, &sid)| (n.clone(), sid))
        .collect();
    let new_manifest = SlabManifest {
        files,
        symbols: snapshot_symbols(),
        shapes: snapshot_shapes(),
        class_ancestors: snapshot_class_ancestors_named(),
        class_fields: layout.class_fields,
        slot_map: layout.slot_map,
        next_slot_id: layout.next_slot_id,
        entry_slot: layout.entry_slot,
        slot_names: layout.slot_names.clone(),
        dispatch_entries,
        slot_debug_entries,
    };
    let manifest_changed = prev_manifest.as_ref().is_none_or(|prev| {
        cold_compiled > 0
            || prev.files != new_manifest.files
            || prev.slot_names != new_manifest.slot_names
            || prev.entry_slot != new_manifest.entry_slot
            || prev.slot_map != new_manifest.slot_map
            || prev.class_fields != new_manifest.class_fields
            || prev.dispatch_entries != new_manifest.dispatch_entries
            || prev.slot_debug_entries != new_manifest.slot_debug_entries
    });
    if manifest_changed {
        sys.set_manifest(&new_manifest)
            .map_err(|e| RubyFrontendError::new(format!("failed to persist manifest: {e}")))?;
    }

    Ok(LoadedRubyProgram {
        entry_slot: layout.entry_slot,
        slot_names: layout.slot_names,
        slot_ids: active_slot_ids,
        cold_compiled,
        warm_hits,
    })
}

/// Parses `.rb` source, checks `red.dust` cache via per-function `Red IR` `SlotKey`
/// with persistent `SlotId` allocation and transitive `rev_deps` invalidation.
pub fn load_ruby_program(
    sys: &ActorSystem,
    source: &str,
    quality: CoatQuality,
) -> Result<LoadedRubyProgram, RubyFrontendError> {
    let sm = SourceMap::from_single("<source>", source);
    load_ruby_program_with_files(
        sys,
        source,
        quality,
        Vec::new(),
        &sm,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

fn build_runtime_crash_diagnostic(sys: &ActorSystem, pid: ActorId, code: i64) -> Diagnostic {
    let err_code = match code {
        -3 => "R0003",
        -20 => "R0020",
        _ => "R0001",
    };
    let info = sys.actor_last_crash(pid);
    let (message, backtrace) = if let Some(ci) = info {
        (ci.message, ci.backtrace)
    } else {
        (format!("actor crashed with exit code {code}"), Vec::new())
    };
    let mut diag = Diagnostic::new(err_code, message);
    if let Some(top) = backtrace.first() {
        if top.file != "<unknown>" && top.file != "<source>" && top.line > 0 {
            if let Ok(text) = fs::read_to_string(&top.file) {
                if let Some(src_line) = text.lines().nth(top.line - 1) {
                    let col = src_line.chars().take_while(|c| c.is_whitespace()).count() + 1;
                    let len = src_line.trim().chars().count().max(1);
                    diag = diag
                        .with_span(SourceSpan {
                            file: top.file.clone(),
                            line: top.line,
                            col,
                            len,
                        })
                        .with_source_line(src_line.to_string());
                }
            }
        }
        if diag.span.is_none() && top.line > 0 {
            diag = diag.with_span(SourceSpan {
                file: top.file.clone(),
                line: top.line,
                col: 1,
                len: 1,
            });
        }
    }
    if code == -3 {
        diag = diag.with_help(
            "increase the limit with `--max-heap-objects <n>` or release references inside loops",
        );
    }
    if !backtrace.is_empty() {
        diag = diag.with_backtrace(backtrace);
    }
    diag
}

/// Spawns an isolated entrypoint actor on `prog.entry_slot`, delivers `init_arg`,
/// waits until all actors settle (or `timeout`), and returns the final state.
pub fn run_ruby_main(
    sys: &ActorSystem,
    prog: &LoadedRubyProgram,
    init_arg: DetachedValue,
    timeout: Duration,
) -> Result<DetachedValue, RubyFrontendError> {
    let pid = sys.spawn(prog.entry_slot, RED_NIL);
    if !sys.send_detached(ActorId(0), pid, init_arg) {
        return Err(RubyFrontendError::new(
            "failed to send initial message to main actor",
        ));
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if rem.is_zero() || !sys.wait_idle(rem) {
            return Err(RubyFrontendError::new(
                "timed out waiting for Ruby actors to finish",
            ));
        }
        if matches!(sys.actor_status(pid), Some(ActorStatus::WaitingReceive)) {
            if std::time::Instant::now() >= deadline {
                return Err(RubyFrontendError::new(
                    "timed out waiting for Ruby main coroutine to resume",
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        break;
    }
    if let Some(ActorStatus::Dead(ExitReason::Crashed(code))) = sys.actor_status(pid) {
        let diag = build_runtime_crash_diagnostic(sys, pid, code);
        return Err(RubyFrontendError::new(diag.render()));
    }
    sys.actor_detached_state(pid)
        .ok_or_else(|| RubyFrontendError::new("main actor state missing"))
}

fn parse_require_relative_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("require_relative")?;
    if let Some(first) = rest.chars().next() {
        if first.is_ascii_alphanumeric() || first == '_' {
            return None;
        }
    }
    let mut arg = rest.trim();
    if let Some(inside) = arg.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        arg = inside.trim();
    }
    if arg.len() >= 2
        && ((arg.starts_with('"') && arg.ends_with('"'))
            || (arg.starts_with('\'') && arg.ends_with('\'')))
    {
        return Some(arg[1..arg.len() - 1].to_string());
    }
    None
}

fn preprocess_recursive(
    path: &Path,
    visiting: &mut HashSet<PathBuf>,
    visited: &mut HashSet<PathBuf>,
    out: &mut String,
    files: &mut Vec<ManifestFileEntry>,
    source_map: &mut SourceMap,
) -> Result<(), RubyFrontendError> {
    let canon = fs::canonicalize(path).map_err(|e| {
        RubyFrontendError::new(format!("failed to resolve '{}': {e}", path.display()))
    })?;
    if visited.contains(&canon) {
        return Ok(());
    }
    if !visiting.insert(canon.clone()) {
        return Err(RubyFrontendError::new(format!(
            "circular require_relative detected at '{}'",
            canon.display()
        )));
    }

    let content = fs::read_to_string(&canon).map_err(|e| {
        RubyFrontendError::new(format!("failed to read '{}': {e}", canon.display()))
    })?;
    let (mtime_ns, size) = file_mtime_ns_and_size(&canon).unwrap_or((0, content.len() as u64));
    let content_hash = SlotKey::from_parts("file", content.as_bytes(), 1).lo;
    let canon_str = canon.to_string_lossy().into_owned();
    files.push(ManifestFileEntry {
        path: canon_str.clone(),
        mtime_ns,
        size,
        content_hash,
    });
    let file_idx = source_map.add_file(canon_str);
    let base_dir = canon.parent().unwrap_or_else(|| Path::new("."));

    for (line_idx, raw_line) in content.lines().enumerate() {
        if let Some(rel) = parse_require_relative_line(raw_line) {
            let mut dep = base_dir.join(&rel);
            if dep.extension().is_none() && !dep.exists() {
                dep.set_extension("rb");
            }
            preprocess_recursive(&dep, visiting, visited, out, files, source_map)?;
        } else {
            out.push_str(raw_line);
            out.push('\n');
            source_map.push_line(file_idx, line_idx + 1, raw_line);
        }
    }

    visiting.remove(&canon);
    visited.insert(canon);
    Ok(())
}

/// Resolves `require_relative` directives recursively and flattens source in load order.
pub fn preprocess_ruby_file(path: &Path) -> Result<String, RubyFrontendError> {
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut out = String::new();
    let mut files = Vec::new();
    let mut source_map = SourceMap::new();
    preprocess_recursive(
        path,
        &mut visiting,
        &mut visited,
        &mut out,
        &mut files,
        &mut source_map,
    )?;
    Ok(out)
}

/// Loads a multi-file `.rb` entrypoint (resolving `require_relative`), skipping file reads
/// and parsing entirely when the `red.dust` manifest matches disk metadata and runtime IDs.
pub fn load_ruby_file(
    sys: &ActorSystem,
    path: &Path,
    quality: CoatQuality,
) -> Result<LoadedRubyProgram, RubyFrontendError> {
    if let Some(manifest) = sys.manifest() {
        if manifest_matches_disk(sys, path, &manifest, quality) {
            let active_slot_ids: BTreeMap<String, SlotId> = manifest
                .slot_names
                .iter()
                .filter_map(|n| manifest.slot_map.get(n).map(|&sid| (n.clone(), sid)))
                .collect();
            let warm_hits = manifest.slot_names.len();
            return Ok(LoadedRubyProgram {
                entry_slot: manifest.entry_slot,
                slot_names: manifest.slot_names,
                slot_ids: active_slot_ids,
                cold_compiled: 0,
                warm_hits,
            });
        }
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut combined = String::new();
    let mut files = Vec::new();
    let mut source_map = SourceMap::new();
    preprocess_recursive(
        path,
        &mut visiting,
        &mut visited,
        &mut combined,
        &mut files,
        &mut source_map,
    )?;
    load_ruby_program_with_files(
        sys,
        &combined,
        quality,
        files,
        &source_map,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

/// Loads a live `.rb` entrypoint linked against pre-compiled portable `.red.pkg` libraries.
/// Package functions, classes, instance methods, and module singleton methods are exposed
/// directly in `layout` so `.rb` code calls them natively via `Inst::CallSlot`, while
/// `.red.pkg` paths remain excluded from `manifest.files` so `--watch` ignores immutable packages.
pub fn load_ruby_file_with_pkgs(
    sys: &ActorSystem,
    path: &Path,
    pkgs: &[RedPkg],
    quality: CoatQuality,
) -> Result<LoadedRubyProgram, RubyFrontendError> {
    let mut external_fns = BTreeMap::new();
    let mut external_class_methods = BTreeMap::new();
    let mut external_class_fields = BTreeMap::new();
    let mut all_pkgs_warm = true;
    for pkg in pkgs {
        let info = link_and_load_pkg(sys, pkg, quality).map_err(RubyFrontendError::new)?;
        if info.cold_compiled > 0 {
            all_pkgs_warm = false;
        }
        external_fns.extend(info.exported_fns);
        external_class_methods.extend(info.exported_class_methods);
        external_class_fields.extend(info.exported_class_fields);
    }
    if all_pkgs_warm {
        if let Some(manifest) = sys.manifest() {
            if manifest_matches_disk(sys, path, &manifest, quality) {
                let active_slot_ids: BTreeMap<String, SlotId> = manifest
                    .slot_names
                    .iter()
                    .filter_map(|n| manifest.slot_map.get(n).map(|&sid| (n.clone(), sid)))
                    .collect();
                let warm_hits = manifest.slot_names.len();
                return Ok(LoadedRubyProgram {
                    entry_slot: manifest.entry_slot,
                    slot_names: manifest.slot_names,
                    slot_ids: active_slot_ids,
                    cold_compiled: 0,
                    warm_hits,
                });
            }
        }
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut combined = String::new();
    let mut files = Vec::new();
    let mut source_map = SourceMap::new();
    preprocess_recursive(
        path,
        &mut visiting,
        &mut visited,
        &mut combined,
        &mut files,
        &mut source_map,
    )?;
    load_ruby_program_with_files(
        sys,
        &combined,
        quality,
        files,
        &source_map,
        &external_fns,
        &external_class_methods,
        &external_class_fields,
    )
}

/// Compiles Ruby source ahead-of-time into a portable, CPU-independent `RedPkg`
/// containing name-linked `Red IR` and explicit relocation patch tables.
pub fn pack_ruby_program(source: &str, pkg_name: &str) -> Result<RedPkg, RubyFrontendError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(tokens);
    let mut prog = parser.parse_program()?;
    let class_ancestors = resolve_program_classes(&mut prog)?;
    for (cls, ancs) in &class_ancestors {
        let cls_sym = intern_symbol(cls);
        let anc_syms: Vec<u32> = ancs.iter().map(|a| intern_symbol(a)).collect();
        register_class_ancestors(cls_sym, anc_syms);
    }
    hoist_program_receives(&mut prog);
    let analysis = assign_and_analyze_closures(&mut prog);
    let layout = build_slot_layout(
        &prog,
        analysis,
        class_ancestors.clone(),
        &BTreeMap::new(),
        0,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )?;
    let _ = compute_program_salt(&prog, &layout.class_shapes, &layout.class_ancestors);

    let rev_slot_names: HashMap<SlotId, String> = layout
        .slot_names
        .iter()
        .zip(layout.slot_ids.iter())
        .map(|(n, &sid)| (sid, n.clone()))
        .collect();

    let fn_min_arity = |def: &FnDef| -> u8 {
        def.params
            .iter()
            .take_while(|p| p.default.is_none())
            .count() as u8
    };

    let mut slot_defs: Vec<(SlotId, &str, u8, u8, bool, SlotSource<'_>)> =
        Vec::with_capacity(layout.slot_names.len());
    let mut idx = 0usize;
    for c in &prog.classes {
        for m in &c.methods {
            slot_defs.push((
                layout.slot_ids[idx],
                &layout.slot_names[idx],
                m.params.len() as u8,
                fn_min_arity(m),
                false,
                SlotSource::Fn(m, Some(&c.name)),
            ));
            idx += 1;
        }
    }
    for md in &prog.modules {
        for m in &md.methods {
            if !m.name.starts_with("self.") {
                continue;
            }
            slot_defs.push((
                layout.slot_ids[idx],
                &layout.slot_names[idx],
                m.params.len() as u8,
                fn_min_arity(m),
                false,
                SlotSource::Fn(m, Some(&md.name)),
            ));
            idx += 1;
        }
    }
    for f in &prog.functions {
        slot_defs.push((
            layout.slot_ids[idx],
            &layout.slot_names[idx],
            f.params.len() as u8,
            fn_min_arity(f),
            true,
            SlotSource::Fn(f, None),
        ));
        idx += 1;
    }
    if !prog.top_level.is_empty() {
        slot_defs.push((
            layout.slot_ids[idx],
            &layout.slot_names[idx],
            0,
            0,
            false,
            SlotSource::TopLevel,
        ));
        idx += 1;
    }
    for c in &layout.closures {
        let cmin = c.params.iter().take_while(|p| p.default.is_none()).count() as u8;
        slot_defs.push((
            layout.slot_ids[idx],
            &layout.slot_names[idx],
            c.params.len() as u8,
            cmin,
            false,
            SlotSource::Closure(c),
        ));
        idx += 1;
    }

    let mut functions = Vec::with_capacity(slot_defs.len());
    for (_slot_id, slot_name, arity, min_arity, is_top_level_fn, src) in slot_defs {
        let (ir, mut relocations) = match src {
            SlotSource::Fn(def, maybe_class) => {
                lower_function_with_relocs(&layout, def, maybe_class)?
            }
            SlotSource::TopLevel => {
                let mut lowerer = FnLowerer::new(&layout, None);
                if stmts_contain_receive(&prog.top_level) {
                    let mut all_set = BTreeSet::new();
                    collect_all_locals_in_stmts(&prog.top_level, &mut all_set);
                    lowerer.begin_coroutine(all_set.into_iter().collect());
                }
                let _ = lowerer.b.param(0);
                let _ = lowerer.b.param(1);
                lowerer.prebox_locals(&layout.top_boxed);
                if !lowerer.coro_enabled {
                    lowerer.known_ints = compute_known_int_locals(
                        &prog.top_level,
                        &[],
                        &[],
                        None,
                        &layout.top_boxed,
                    );
                }
                lowerer.finish_with_relocs(&prog.top_level)?
            }
            SlotSource::Closure(plan) => lower_closure_slot_with_relocs(&layout, plan)?,
        };
        for (inst_idx, inst) in ir.insts.iter().enumerate() {
            if let Inst::CallSlot { slot_id, .. } = *inst {
                let target = rev_slot_names.get(&slot_id).cloned().ok_or_else(|| {
                    RubyFrontendError::new(format!(
                        "unresolved internal CallSlot({slot_id}) in {slot_name}"
                    ))
                })?;
                relocations.push(IrRelocation {
                    inst_index: inst_idx as u32,
                    kind: RelocKind::SlotCall,
                    target,
                });
            }
        }
        functions.push(PkgFunction {
            name: slot_name.to_string(),
            arity,
            min_arity,
            is_top_level_fn,
            ir,
            relocations,
        });
    }

    let mut ancestors_vec: Vec<(String, Vec<String>)> = class_ancestors.into_iter().collect();
    ancestors_vec.sort_by(|a, b| a.0.cmp(&b.0));
    let class_fields_vec: Vec<(String, Vec<String>)> = layout.class_fields.into_iter().collect();

    Ok(RedPkg {
        name: pkg_name.to_string(),
        source_lang: "ruby".to_string(),
        class_ancestors: ancestors_vec,
        class_fields: class_fields_vec,
        functions,
    })
}

/// Resolves `require_relative` directives from `path` and compiles them into a portable `RedPkg`.
pub fn pack_ruby_file(path: &Path, pkg_name: &str) -> Result<RedPkg, RubyFrontendError> {
    let combined = preprocess_ruby_file(path)?;
    pack_ruby_program(&combined, pkg_name)
}

/// Live hot-reload poll helper for `--watch`: checks `mtime_ns`/`size` of all tracked
/// source files in `sys.manifest()` and returns `Ok(None)` without reading or parsing
/// when unchanged. On change, performs a full parse/lower before mutating any live
/// dispatch slots so syntax errors never disrupt running actors.
pub fn reload_ruby_file_if_changed(
    sys: &ActorSystem,
    path: &Path,
    quality: CoatQuality,
) -> Result<Option<LoadedRubyProgram>, RubyFrontendError> {
    if let Some(manifest) = sys.manifest() {
        if manifest_matches_disk(sys, path, &manifest, quality) {
            return Ok(None);
        }
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut combined = String::new();
    let mut files = Vec::new();
    let mut source_map = SourceMap::new();
    preprocess_recursive(
        path,
        &mut visiting,
        &mut visited,
        &mut combined,
        &mut files,
        &mut source_map,
    )?;
    load_ruby_program_with_files(
        sys,
        &combined,
        quality,
        files,
        &source_map,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
    .map(Some)
}

/// Live hot-reload poll helper for `--watch` when linked against immutable `.red.pkg`
/// libraries: returns `Ok(None)` without reading or parsing when `sys.manifest()` matches
/// disk, otherwise re-resolves external package bindings and reloads only changed slots.
pub fn reload_ruby_file_if_changed_with_pkgs(
    sys: &ActorSystem,
    path: &Path,
    pkgs: &[RedPkg],
    quality: CoatQuality,
) -> Result<Option<LoadedRubyProgram>, RubyFrontendError> {
    if let Some(manifest) = sys.manifest() {
        if manifest_matches_disk(sys, path, &manifest, quality) {
            return Ok(None);
        }
    }
    let mut external_fns = BTreeMap::new();
    let mut external_class_methods = BTreeMap::new();
    let mut external_class_fields = BTreeMap::new();
    for pkg in pkgs {
        let info = link_and_load_pkg(sys, pkg, quality).map_err(RubyFrontendError::new)?;
        external_fns.extend(info.exported_fns);
        external_class_methods.extend(info.exported_class_methods);
        external_class_fields.extend(info.exported_class_fields);
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut combined = String::new();
    let mut files = Vec::new();
    let mut source_map = SourceMap::new();
    preprocess_recursive(
        path,
        &mut visiting,
        &mut visited,
        &mut combined,
        &mut files,
        &mut source_map,
    )?;
    load_ruby_program_with_files(
        sys,
        &combined,
        quality,
        files,
        &source_map,
        &external_fns,
        &external_class_methods,
        &external_class_fields,
    )
    .map(Some)
}
