use std::collections::{BTreeMap, HashMap, HashSet};

use crate::hash::SlotId;
use crate::value::{intern_shape, intern_symbol, register_class_shape};

use super::ast::{
    AssignTarget, BinOp, Block, ClassDef, Expr, FnDef, KwParamSpec, ModuleDef, ParamSpec, Program,
    Stmt, UnaryOp, is_class_method_name,
};
use super::coro::stmts_contain_receive;
use super::lexer::RubyFrontendError;

fn collect_symbols_in_expr(expr: &Expr, acc: &mut Vec<(String, u32)>) {
    match expr {
        Expr::Sym(s) | Expr::Const(s) | Expr::Str(s) => acc.push((s.clone(), intern_symbol(s))),
        Expr::Ivar(s) => acc.push((s.clone(), intern_symbol(s))),
        Expr::Array(items) => {
            for item in items {
                collect_symbols_in_expr(item, acc);
            }
        }
        Expr::Hash(entries) => {
            for (k, v) in entries {
                collect_symbols_in_expr(k, acc);
                collect_symbols_in_expr(v, acc);
            }
        }
        Expr::Unary(_, e) => collect_symbols_in_expr(e, acc),
        Expr::Binary(_, l, r) | Expr::Index(l, r) => {
            collect_symbols_in_expr(l, acc);
            collect_symbols_in_expr(r, acc);
        }
        Expr::Call {
            name,
            args,
            kw_args,
            block,
            block_arg,
        } => {
            if matches!(name.as_str(), "env_get") {
                acc.push((name.clone(), intern_symbol(name)));
            }
            for a in args {
                collect_symbols_in_expr(a, acc);
            }
            for (k, v) in kw_args {
                acc.push((k.clone(), intern_symbol(k)));
                collect_symbols_in_expr(v, acc);
            }
            if let Some(blk) = block {
                for p in &blk.params {
                    if let Some(d) = &p.default {
                        collect_symbols_in_expr(d, acc);
                    }
                }
                collect_symbols_in_stmts(&blk.body, acc);
            }
            if let Some(ba) = block_arg {
                collect_symbols_in_expr(ba, acc);
            }
        }
        Expr::Lambda { params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    collect_symbols_in_expr(d, acc);
                }
            }
            collect_symbols_in_stmts(body, acc);
        }
        Expr::Yield(args) => {
            let err_s = "LocalJumpError: no block given (yield)".to_string();
            let err_id = intern_symbol(&err_s);
            acc.push((err_s, err_id));
            for a in args {
                collect_symbols_in_expr(a, acc);
            }
        }
        Expr::BlockGiven => {}
        Expr::Defined(inner) => collect_symbols_in_expr(inner, acc),
        Expr::IndexCompoundAssign {
            target, key, value, ..
        } => {
            collect_symbols_in_expr(target, acc);
            collect_symbols_in_expr(key, acc);
            collect_symbols_in_expr(value, acc);
        }
        Expr::MethodCall {
            receiver,
            method,
            args,
            kw_args,
            block,
            block_arg,
        }
        | Expr::SafeCall {
            receiver,
            method,
            args,
            kw_args,
            block,
            block_arg,
        } => {
            if let Expr::Const(cls) = receiver.as_ref() {
                if cls == "JSON" && args.len() == 1 {
                    if method == "parse" {
                        acc.push(("json_parse".to_string(), intern_symbol("json_parse")));
                    } else if method == "generate" {
                        acc.push(("json_generate".to_string(), intern_symbol("json_generate")));
                    }
                } else if cls == "File" {
                    let nif = match method.as_str() {
                        "read" => Some("fs_read"),
                        "write" => Some("fs_write"),
                        "append" => Some("fs_append"),
                        "exist?" | "exists?" => Some("fs_exists"),
                        "delete" => Some("fs_delete"),
                        "stat" => Some("fs_stat"),
                        _ => None,
                    };
                    if let Some(nn) = nif {
                        acc.push((nn.to_string(), intern_symbol(nn)));
                    }
                } else if cls == "Dir" {
                    let nif = match method.as_str() {
                        "entries" => Some("dir_entries"),
                        "mkdir" | "mkdir_p" => Some("dir_mkdir_p"),
                        "rmdir" => Some("dir_rmdir"),
                        _ => None,
                    };
                    if let Some(nn) = nif {
                        acc.push((nn.to_string(), intern_symbol(nn)));
                    }
                } else if cls == "Time" {
                    let nif = match method.as_str() {
                        "now" | "now_f" => Some("time_now_f"),
                        "now_ms" => Some("time_now_ms"),
                        "monotonic_ms" => Some("time_monotonic_ms"),
                        "monotonic_us" => Some("time_monotonic_us"),
                        "monotonic_ns" => Some("time_monotonic_ns"),
                        "monotonic_f" => Some("time_monotonic_f"),
                        _ => None,
                    };
                    if let Some(nn) = nif {
                        acc.push((nn.to_string(), intern_symbol(nn)));
                    }
                }
            }
            if method == "split" && args.is_empty() {
                acc.push((" ".to_string(), intern_symbol(" ")));
            } else if method == "join" && args.is_empty() {
                acc.push((String::new(), intern_symbol("")));
            }
            if !matches!(
                method.as_str(),
                "nil?"
                    | "to_s"
                    | "freeze"
                    | "length"
                    | "size"
                    | "push"
                    | "include?"
                    | "cover?"
                    | "split"
                    | "strip"
                    | "join"
                    | "start_with?"
                    | "end_with?"
                    | "gsub"
                    | "sub"
                    | "match"
                    | "match?"
                    | "scan"
                    | "source"
                    | "to_i"
                    | "to_f"
                    | "to_a"
                    | "first"
                    | "begin"
                    | "last"
                    | "end"
                    | "min"
                    | "max"
                    | "exclude_end?"
                    | "class"
                    | "is_a?"
                    | "kind_of?"
                    | "instance_of?"
                    | "respond_to?"
                    | "keys"
                    | "values"
                    | "delete"
                    | "has_key?"
                    | "key?"
                    | "empty?"
                    | "each"
                    | "map"
                    | "select"
                    | "reject"
                    | "find"
                    | "detect"
                    | "any?"
                    | "all?"
                    | "each_with_index"
                    | "reduce"
                    | "inject"
                    | "times"
                    | "call"
            ) {
                let err_s = format!("NoMethodError: undefined method '{method}'");
                let err_id = intern_symbol(&err_s);
                acc.push((err_s, err_id));
            }
            collect_symbols_in_expr(receiver, acc);
            for a in args {
                collect_symbols_in_expr(a, acc);
            }
            for (k, v) in kw_args {
                acc.push((k.clone(), intern_symbol(k)));
                collect_symbols_in_expr(v, acc);
            }
            if let Some(blk) = block {
                for p in &blk.params {
                    if let Some(d) = &p.default {
                        collect_symbols_in_expr(d, acc);
                    }
                }
                collect_symbols_in_stmts(&blk.body, acc);
            }
            if let Some(ba) = block_arg {
                collect_symbols_in_expr(ba, acc);
            }
        }
        Expr::NewObject {
            class_name,
            args,
            kw_args,
        } => {
            acc.push((class_name.clone(), intern_symbol(class_name)));
            for a in args {
                collect_symbols_in_expr(a, acc);
            }
            for (k, v) in kw_args {
                acc.push((k.clone(), intern_symbol(k)));
                collect_symbols_in_expr(v, acc);
            }
        }
        Expr::Range { start, end, .. } => {
            collect_symbols_in_expr(start, acc);
            collect_symbols_in_expr(end, acc);
        }
        Expr::Regex { pattern, .. } => {
            acc.push((pattern.clone(), intern_symbol(pattern)));
        }
        Expr::Splat(inner) | Expr::DoubleSplat(inner) => {
            collect_symbols_in_expr(inner, acc);
        }
        Expr::Super {
            explicit_args,
            kw_args,
            block,
            block_arg,
        } => {
            if let Some(args) = explicit_args {
                for a in args {
                    collect_symbols_in_expr(a, acc);
                }
            }
            for (k, v) in kw_args {
                acc.push((k.clone(), intern_symbol(k)));
                collect_symbols_in_expr(v, acc);
            }
            if let Some(blk) = block {
                for p in &blk.params {
                    if let Some(d) = &p.default {
                        collect_symbols_in_expr(d, acc);
                    }
                }
                collect_symbols_in_stmts(&blk.body, acc);
            }
            if let Some(ba) = block_arg {
                collect_symbols_in_expr(ba, acc);
            }
        }
        Expr::If {
            cond,
            then_body,
            else_body,
        } => {
            collect_symbols_in_expr(cond, acc);
            collect_symbols_in_stmts(then_body, acc);
            collect_symbols_in_stmts(else_body, acc);
        }
        Expr::Case {
            subject,
            whens,
            else_body,
        } => {
            collect_symbols_in_expr(subject, acc);
            for (pats, body) in whens {
                for p in pats {
                    collect_symbols_in_expr(p, acc);
                }
                collect_symbols_in_stmts(body, acc);
            }
            collect_symbols_in_stmts(else_body, acc);
        }
        Expr::Begin {
            body,
            rescue_body,
            ensure_body,
            ..
        } => {
            collect_symbols_in_stmts(body, acc);
            collect_symbols_in_stmts(rescue_body, acc);
            collect_symbols_in_stmts(ensure_body, acc);
        }
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Var(_)
        | Expr::SelfRef => {}
    }
}

fn collect_symbols_in_stmts(stmts: &[Stmt], acc: &mut Vec<(String, u32)>) {
    for stmt in stmts {
        match stmt {
            Stmt::Assign { value, .. }
            | Stmt::CompoundAssign { value, .. }
            | Stmt::OrAssign { value, .. }
            | Stmt::AndAssign { value, .. } => {
                collect_symbols_in_expr(value, acc);
            }
            Stmt::MultiAssign { targets, values } => {
                for t in targets {
                    if let AssignTarget::Ivar(n) | AssignTarget::SplatIvar(n) = t {
                        acc.push((n.clone(), intern_symbol(n)));
                    }
                }
                for v in values {
                    collect_symbols_in_expr(v, acc);
                }
            }
            Stmt::IvarAssign { name, value }
            | Stmt::IvarCompoundAssign { name, value, .. }
            | Stmt::IvarOrAssign { name, value }
            | Stmt::IvarAndAssign { name, value } => {
                acc.push((name.clone(), intern_symbol(name)));
                collect_symbols_in_expr(value, acc);
            }
            Stmt::IndexAssign { target, key, value }
            | Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                collect_symbols_in_expr(target, acc);
                collect_symbols_in_expr(key, acc);
                collect_symbols_in_expr(value, acc);
            }
            Stmt::AttrOrAssign {
                receiver,
                method,
                value,
            }
            | Stmt::AttrAndAssign {
                receiver,
                method,
                value,
            } => {
                let err_s = format!("NoMethodError: undefined method '{method}'");
                acc.push((err_s.clone(), intern_symbol(&err_s)));
                let err_w = format!("NoMethodError: undefined method '{method}='");
                acc.push((err_w.clone(), intern_symbol(&err_w)));
                collect_symbols_in_expr(receiver, acc);
                collect_symbols_in_expr(value, acc);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_symbols_in_expr(cond, acc);
                collect_symbols_in_stmts(then_body, acc);
                collect_symbols_in_stmts(else_body, acc);
            }
            Stmt::While { cond, body } => {
                collect_symbols_in_expr(cond, acc);
                collect_symbols_in_stmts(body, acc);
            }
            Stmt::Raise(e) | Stmt::Return(Some(e)) | Stmt::Expr(e) => {
                collect_symbols_in_expr(e, acc)
            }
            Stmt::Break | Stmt::Next | Stmt::Return(None) => {}
        }
    }
}

fn collect_symbols_in_fn(f: &FnDef, acc: &mut Vec<(String, u32)>) {
    for p in &f.params {
        if let Some(d) = &p.default {
            collect_symbols_in_expr(d, acc);
        }
    }
    for kp in &f.kw_params {
        if let Some(d) = &kp.default {
            collect_symbols_in_expr(d, acc);
        }
    }
    collect_symbols_in_stmts(&f.body, acc);
}

fn flatten_class_methods(
    class_name: &str,
    class_map: &HashMap<String, &ClassDef>,
    module_map: &HashMap<String, &ModuleDef>,
    visiting: &mut HashSet<String>,
    resolved: &mut HashMap<String, Vec<FnDef>>,
    ancestors_out: &mut HashMap<String, Vec<String>>,
) -> Result<(Vec<FnDef>, Vec<String>), RubyFrontendError> {
    if let (Some(cached), Some(anc)) = (resolved.get(class_name), ancestors_out.get(class_name)) {
        return Ok((cached.clone(), anc.clone()));
    }
    if !visiting.insert(class_name.to_string()) {
        return Err(RubyFrontendError::new(format!(
            "circular class inheritance involving '{class_name}'"
        )));
    }
    let cdef = class_map
        .get(class_name)
        .ok_or_else(|| RubyFrontendError::new(format!("unknown superclass '{class_name}'")))?;

    let mut ordered: Vec<FnDef> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    let insert_method =
        |m: &FnDef, ordered: &mut Vec<FnDef>, positions: &mut HashMap<String, usize>| {
            if let Some(&idx) = positions.get(&m.name) {
                let mut displaced = ordered[idx].clone();
                let synth_name = format!("__super_{}_{}", ordered.len(), displaced.name);
                displaced.name = synth_name.clone();
                ordered.push(displaced);
                let mut replacement = m.clone();
                if replacement.super_target.is_none() {
                    replacement.super_target = Some(synth_name);
                }
                ordered[idx] = replacement;
            } else {
                positions.insert(m.name.clone(), ordered.len());
                ordered.push(m.clone());
            }
        };

    let mut anc_seen = HashSet::new();
    let mut anc_list = Vec::new();
    anc_seen.insert(class_name.to_string());
    anc_list.push(class_name.to_string());
    for mod_name in cdef.includes.iter().rev() {
        if anc_seen.insert(mod_name.clone()) {
            anc_list.push(mod_name.clone());
        }
    }

    if let Some(parent_name) = &cdef.parent {
        let (parent_methods, parent_anc) = flatten_class_methods(
            parent_name,
            class_map,
            module_map,
            visiting,
            resolved,
            ancestors_out,
        )?;
        for m in &parent_methods {
            if !m.name.starts_with("__super_") {
                insert_method(m, &mut ordered, &mut positions);
            } else {
                ordered.push(m.clone());
            }
        }
        for pa in parent_anc {
            if anc_seen.insert(pa.clone()) {
                anc_list.push(pa);
            }
        }
    }

    for mod_name in &cdef.includes {
        let mdef = module_map.get(mod_name).ok_or_else(|| {
            RubyFrontendError::new(format!(
                "unknown module '{mod_name}' included in class '{class_name}'"
            ))
        })?;
        for m in &mdef.methods {
            if m.name.starts_with("self.") {
                continue;
            }
            insert_method(m, &mut ordered, &mut positions);
        }
    }

    for m in &cdef.methods {
        insert_method(m, &mut ordered, &mut positions);
    }

    visiting.remove(class_name);
    resolved.insert(class_name.to_string(), ordered.clone());
    ancestors_out.insert(class_name.to_string(), anc_list.clone());
    Ok((ordered, anc_list))
}

#[derive(Clone, Debug)]
pub(super) struct ClassShapeLayout {
    pub(super) shape_id: u32,
    pub(super) field_slots: HashMap<String, usize>,
    pub(super) field_syms: Vec<u32>,
}

fn collect_ivars_in_expr(expr: &Expr, seen: &mut HashSet<String>, out: &mut Vec<String>) {
    match expr {
        Expr::Ivar(name) => {
            if seen.insert(name.clone()) {
                out.push(name.clone());
            }
        }
        Expr::Array(items) | Expr::Yield(items) => {
            for e in items {
                collect_ivars_in_expr(e, seen, out);
            }
        }
        Expr::Hash(entries) => {
            for (k, v) in entries {
                collect_ivars_in_expr(k, seen, out);
                collect_ivars_in_expr(v, seen, out);
            }
        }
        Expr::Unary(_, inner) => collect_ivars_in_expr(inner, seen, out),
        Expr::Binary(_, l, r) | Expr::Index(l, r) => {
            collect_ivars_in_expr(l, seen, out);
            collect_ivars_in_expr(r, seen, out);
        }
        Expr::Call {
            args,
            kw_args,
            block,
            block_arg,
            ..
        } => {
            for a in args {
                collect_ivars_in_expr(a, seen, out);
            }
            for (_, v) in kw_args {
                collect_ivars_in_expr(v, seen, out);
            }
            if let Some(b) = block {
                collect_ivars_in_stmts(&b.body, seen, out);
            }
            if let Some(ba) = block_arg {
                collect_ivars_in_expr(ba, seen, out);
            }
        }
        Expr::MethodCall {
            receiver,
            args,
            kw_args,
            block,
            block_arg,
            ..
        }
        | Expr::SafeCall {
            receiver,
            args,
            kw_args,
            block,
            block_arg,
            ..
        } => {
            collect_ivars_in_expr(receiver, seen, out);
            for a in args {
                collect_ivars_in_expr(a, seen, out);
            }
            for (_, v) in kw_args {
                collect_ivars_in_expr(v, seen, out);
            }
            if let Some(b) = block {
                collect_ivars_in_stmts(&b.body, seen, out);
            }
            if let Some(ba) = block_arg {
                collect_ivars_in_expr(ba, seen, out);
            }
        }
        Expr::Super {
            explicit_args,
            kw_args,
            block,
            block_arg,
        } => {
            if let Some(args) = explicit_args {
                for a in args {
                    collect_ivars_in_expr(a, seen, out);
                }
            }
            for (_, v) in kw_args {
                collect_ivars_in_expr(v, seen, out);
            }
            if let Some(b) = block {
                collect_ivars_in_stmts(&b.body, seen, out);
            }
            if let Some(ba) = block_arg {
                collect_ivars_in_expr(ba, seen, out);
            }
        }
        Expr::Range { start, end, .. } => {
            collect_ivars_in_expr(start, seen, out);
            collect_ivars_in_expr(end, seen, out);
        }
        Expr::Splat(inner) | Expr::DoubleSplat(inner) => {
            collect_ivars_in_expr(inner, seen, out);
        }
        Expr::Regex { .. } => {}
        Expr::Lambda { body, .. } => collect_ivars_in_stmts(body, seen, out),
        Expr::NewObject { args, kw_args, .. } => {
            for a in args {
                collect_ivars_in_expr(a, seen, out);
            }
            for (_, v) in kw_args {
                collect_ivars_in_expr(v, seen, out);
            }
        }
        Expr::If {
            cond,
            then_body,
            else_body,
        } => {
            collect_ivars_in_expr(cond, seen, out);
            collect_ivars_in_stmts(then_body, seen, out);
            collect_ivars_in_stmts(else_body, seen, out);
        }
        Expr::Case {
            subject,
            whens,
            else_body,
        } => {
            collect_ivars_in_expr(subject, seen, out);
            for (pats, body) in whens {
                for p in pats {
                    collect_ivars_in_expr(p, seen, out);
                }
                collect_ivars_in_stmts(body, seen, out);
            }
            collect_ivars_in_stmts(else_body, seen, out);
        }
        Expr::Begin {
            body,
            rescue_body,
            ensure_body,
            ..
        } => {
            collect_ivars_in_stmts(body, seen, out);
            collect_ivars_in_stmts(rescue_body, seen, out);
            collect_ivars_in_stmts(ensure_body, seen, out);
        }
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Sym(_)
        | Expr::Const(_)
        | Expr::Str(_)
        | Expr::Var(_)
        | Expr::SelfRef
        | Expr::BlockGiven => {}
        Expr::Defined(inner) => collect_ivars_in_expr(inner, seen, out),
        Expr::IndexCompoundAssign {
            target, key, value, ..
        } => {
            collect_ivars_in_expr(target, seen, out);
            collect_ivars_in_expr(key, seen, out);
            collect_ivars_in_expr(value, seen, out);
        }
    }
}

fn collect_ivars_in_stmts(stmts: &[Stmt], seen: &mut HashSet<String>, out: &mut Vec<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::IvarAssign { name, value }
            | Stmt::IvarCompoundAssign { name, value, .. }
            | Stmt::IvarOrAssign { name, value }
            | Stmt::IvarAndAssign { name, value } => {
                if seen.insert(name.clone()) {
                    out.push(name.clone());
                }
                collect_ivars_in_expr(value, seen, out);
            }
            Stmt::MultiAssign { targets, values } => {
                for t in targets {
                    if let AssignTarget::Ivar(n) | AssignTarget::SplatIvar(n) = t {
                        if seen.insert(n.clone()) {
                            out.push(n.clone());
                        }
                    }
                }
                for v in values {
                    collect_ivars_in_expr(v, seen, out);
                }
            }
            Stmt::Assign { value, .. }
            | Stmt::CompoundAssign { value, .. }
            | Stmt::OrAssign { value, .. }
            | Stmt::AndAssign { value, .. } => {
                collect_ivars_in_expr(value, seen, out);
            }
            Stmt::IndexAssign { target, key, value }
            | Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                collect_ivars_in_expr(target, seen, out);
                collect_ivars_in_expr(key, seen, out);
                collect_ivars_in_expr(value, seen, out);
            }
            Stmt::AttrOrAssign {
                receiver, value, ..
            }
            | Stmt::AttrAndAssign {
                receiver, value, ..
            } => {
                collect_ivars_in_expr(receiver, seen, out);
                collect_ivars_in_expr(value, seen, out);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_ivars_in_expr(cond, seen, out);
                collect_ivars_in_stmts(then_body, seen, out);
                collect_ivars_in_stmts(else_body, seen, out);
            }
            Stmt::While { cond, body } => {
                collect_ivars_in_expr(cond, seen, out);
                collect_ivars_in_stmts(body, seen, out);
            }
            Stmt::Raise(e) | Stmt::Expr(e) => collect_ivars_in_expr(e, seen, out),
            Stmt::Return(Some(e)) => collect_ivars_in_expr(e, seen, out),
            Stmt::Return(None) | Stmt::Break | Stmt::Next => {}
        }
    }
}

fn resolve_class_ivar_order(
    class_name: &str,
    class_map: &HashMap<String, &ClassDef>,
    cache: &mut HashMap<String, Vec<String>>,
) -> Vec<String> {
    if let Some(ordered) = cache.get(class_name) {
        return ordered.clone();
    }
    let Some(cdef) = class_map.get(class_name) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    if let Some(parent_name) = &cdef.parent {
        for iv in resolve_class_ivar_order(parent_name, class_map, cache) {
            if seen.insert(iv.clone()) {
                ordered.push(iv);
            }
        }
    }
    for m in &cdef.methods {
        if is_class_method_name(&m.name) {
            continue;
        }
        for p in &m.params {
            if let Some(d) = &p.default {
                collect_ivars_in_expr(d, &mut seen, &mut ordered);
            }
        }
        for kp in &m.kw_params {
            if let Some(d) = &kp.default {
                collect_ivars_in_expr(d, &mut seen, &mut ordered);
            }
        }
        collect_ivars_in_stmts(&m.body, &mut seen, &mut ordered);
    }
    cache.insert(class_name.to_string(), ordered.clone());
    ordered
}

fn compute_class_shapes(
    prog: &Program,
    prev_class_fields: &BTreeMap<String, Vec<String>>,
) -> (
    HashMap<String, ClassShapeLayout>,
    BTreeMap<String, Vec<String>>,
) {
    let class_map: HashMap<String, &ClassDef> =
        prog.classes.iter().map(|c| (c.name.clone(), c)).collect();
    let mut cache = HashMap::new();
    let mut layouts = HashMap::new();
    let mut next_class_fields = prev_class_fields.clone();
    for c in &prog.classes {
        let discovered = resolve_class_ivar_order(&c.name, &class_map, &mut cache);
        // Append-only live shape evolution: preserve existing @ivar slot indices
        // across hot-reloads and append newly introduced @ivars strictly at the end.
        let ivars = if let Some(prev) = prev_class_fields.get(&c.name) {
            let mut merged = prev.clone();
            let mut seen: HashSet<String> = merged.iter().cloned().collect();
            for iv in discovered {
                if seen.insert(iv.clone()) {
                    merged.push(iv);
                }
            }
            merged
        } else {
            discovered
        };
        let mut field_slots = HashMap::with_capacity(ivars.len());
        let mut field_syms = Vec::with_capacity(ivars.len());
        for (idx, iv) in ivars.iter().enumerate() {
            field_syms.push(intern_symbol(iv));
            field_slots.insert(iv.clone(), idx);
        }
        let shape_id = intern_shape(&field_syms);
        register_class_shape(intern_symbol(&c.name), shape_id);
        next_class_fields.insert(c.name.clone(), ivars);
        layouts.insert(
            c.name.clone(),
            ClassShapeLayout {
                shape_id,
                field_slots,
                field_syms,
            },
        );
    }
    (layouts, next_class_fields)
}

pub(super) fn expr_is_known_int_static(expr: &Expr, known_ints: &HashSet<String>) -> bool {
    match expr {
        Expr::Int(_) => true,
        Expr::Var(name) => known_ints.contains(name),
        Expr::Unary(UnaryOp::Neg, inner) => expr_is_known_int_static(inner, known_ints),
        Expr::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod, lhs, rhs) => {
            expr_is_known_int_static(lhs, known_ints) && expr_is_known_int_static(rhs, known_ints)
        }
        _ => false,
    }
}

struct KnownIntScan<'a> {
    excluded: &'a HashSet<String>,
    bad: HashSet<String>,
    assigns: Vec<(String, &'a Expr, Option<BinOp>)>,
}

impl<'a> KnownIntScan<'a> {
    fn scan_expr(&mut self, expr: &'a Expr, assigned: &mut HashSet<String>) {
        match expr {
            Expr::Var(name) => {
                if !assigned.contains(name) {
                    self.bad.insert(name.clone());
                }
            }
            Expr::Array(items) | Expr::Yield(items) => {
                for e in items {
                    self.scan_expr(e, assigned);
                }
            }
            Expr::Hash(entries) => {
                for (k, v) in entries {
                    self.scan_expr(k, assigned);
                    self.scan_expr(v, assigned);
                }
            }
            Expr::Unary(_, inner) => self.scan_expr(inner, assigned),
            Expr::Binary(op, l, r) => {
                if matches!(op, BinOp::And | BinOp::Or) {
                    self.scan_expr(l, assigned);
                    let mut branch_a = assigned.clone();
                    self.scan_expr(r, &mut branch_a);
                } else {
                    self.scan_expr(l, assigned);
                    self.scan_expr(r, assigned);
                }
            }
            Expr::Range { start, end, .. } | Expr::Index(start, end) => {
                self.scan_expr(start, assigned);
                self.scan_expr(end, assigned);
            }
            Expr::Splat(inner) | Expr::DoubleSplat(inner) => {
                self.scan_expr(inner, assigned);
            }
            Expr::Regex { .. } => {}
            Expr::Call {
                args,
                kw_args,
                block,
                block_arg,
                ..
            } => {
                for a in args {
                    self.scan_expr(a, assigned);
                }
                for (_, v) in kw_args {
                    self.scan_expr(v, assigned);
                }
                if let Some(ba) = block_arg {
                    self.scan_expr(ba, assigned);
                }
                if let Some(b) = block {
                    for p in &b.params {
                        self.bad.insert(p.name.clone());
                    }
                    let mut sub = assigned.clone();
                    self.scan_stmts(&b.body, &mut sub);
                }
            }
            Expr::MethodCall {
                receiver,
                args,
                kw_args,
                block,
                block_arg,
                ..
            }
            | Expr::SafeCall {
                receiver,
                args,
                kw_args,
                block,
                block_arg,
                ..
            } => {
                self.scan_expr(receiver, assigned);
                for a in args {
                    self.scan_expr(a, assigned);
                }
                for (_, v) in kw_args {
                    self.scan_expr(v, assigned);
                }
                if let Some(ba) = block_arg {
                    self.scan_expr(ba, assigned);
                }
                if let Some(b) = block {
                    for p in &b.params {
                        self.bad.insert(p.name.clone());
                    }
                    let mut sub = assigned.clone();
                    self.scan_stmts(&b.body, &mut sub);
                }
            }
            Expr::Super {
                explicit_args,
                kw_args,
                block,
                block_arg,
            } => {
                if let Some(args) = explicit_args {
                    for a in args {
                        self.scan_expr(a, assigned);
                    }
                }
                for (_, v) in kw_args {
                    self.scan_expr(v, assigned);
                }
                if let Some(ba) = block_arg {
                    self.scan_expr(ba, assigned);
                }
                if let Some(b) = block {
                    for p in &b.params {
                        self.bad.insert(p.name.clone());
                    }
                    let mut sub = assigned.clone();
                    self.scan_stmts(&b.body, &mut sub);
                }
            }
            Expr::Lambda { params, body, .. } => {
                for p in params {
                    self.bad.insert(p.name.clone());
                }
                let mut sub = assigned.clone();
                self.scan_stmts(body, &mut sub);
            }
            Expr::NewObject { args, kw_args, .. } => {
                for a in args {
                    self.scan_expr(a, assigned);
                }
                for (_, v) in kw_args {
                    self.scan_expr(v, assigned);
                }
            }
            Expr::If {
                cond,
                then_body,
                else_body,
            } => {
                self.scan_expr(cond, assigned);
                let mut then_a = assigned.clone();
                self.scan_stmts(then_body, &mut then_a);
                let mut else_a = assigned.clone();
                self.scan_stmts(else_body, &mut else_a);
                for k in then_a.intersection(&else_a) {
                    assigned.insert(k.clone());
                }
            }
            Expr::Case {
                subject,
                whens,
                else_body,
            } => {
                self.scan_expr(subject, assigned);
                for (pats, body) in whens {
                    for p in pats {
                        self.scan_expr(p, assigned);
                    }
                    let mut sub = assigned.clone();
                    self.scan_stmts(body, &mut sub);
                }
                let mut sub_else = assigned.clone();
                self.scan_stmts(else_body, &mut sub_else);
            }
            Expr::Begin {
                body,
                rescue_var,
                rescue_body,
                ensure_body,
            } => {
                if let Some(rv) = rescue_var {
                    self.bad.insert(rv.clone());
                }
                let mut b_a = assigned.clone();
                self.scan_stmts(body, &mut b_a);
                let mut r_a = assigned.clone();
                self.scan_stmts(rescue_body, &mut r_a);
                let mut e_a = assigned.clone();
                self.scan_stmts(ensure_body, &mut e_a);
            }
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Bool(_)
            | Expr::Nil
            | Expr::Sym(_)
            | Expr::Const(_)
            | Expr::Str(_)
            | Expr::Ivar(_)
            | Expr::SelfRef
            | Expr::BlockGiven => {}
            Expr::Defined(inner) => self.scan_expr(inner, assigned),
            Expr::IndexCompoundAssign {
                target, key, value, ..
            } => {
                self.scan_expr(target, assigned);
                self.scan_expr(key, assigned);
                self.scan_expr(value, assigned);
            }
        }
    }

    fn scan_stmts(&mut self, stmts: &'a [Stmt], assigned: &mut HashSet<String>) {
        for stmt in stmts {
            match stmt {
                Stmt::Assign { name, value } => {
                    self.scan_expr(value, assigned);
                    self.assigns.push((name.clone(), value, None));
                    if !self.excluded.contains(name) {
                        assigned.insert(name.clone());
                    }
                }
                Stmt::MultiAssign { targets, values } => {
                    for v in values {
                        self.scan_expr(v, assigned);
                    }
                    for t in targets {
                        if let AssignTarget::Local(n) | AssignTarget::SplatLocal(n) = t {
                            self.bad.insert(n.clone());
                        }
                    }
                }
                Stmt::CompoundAssign { name, op, value } => {
                    if !assigned.contains(name) {
                        self.bad.insert(name.clone());
                    }
                    self.scan_expr(value, assigned);
                    self.assigns.push((name.clone(), value, Some(*op)));
                }
                Stmt::OrAssign { name, value } | Stmt::AndAssign { name, value } => {
                    self.bad.insert(name.clone());
                    let mut branch_a = assigned.clone();
                    self.scan_expr(value, &mut branch_a);
                }
                Stmt::IvarAssign { value, .. }
                | Stmt::IvarCompoundAssign { value, .. }
                | Stmt::IvarOrAssign { value, .. }
                | Stmt::IvarAndAssign { value, .. } => {
                    self.scan_expr(value, assigned);
                }
                Stmt::IndexAssign { target, key, value }
                | Stmt::IndexOrAssign { target, key, value }
                | Stmt::IndexAndAssign { target, key, value } => {
                    self.scan_expr(target, assigned);
                    self.scan_expr(key, assigned);
                    self.scan_expr(value, assigned);
                }
                Stmt::AttrOrAssign {
                    receiver, value, ..
                }
                | Stmt::AttrAndAssign {
                    receiver, value, ..
                } => {
                    self.scan_expr(receiver, assigned);
                    self.scan_expr(value, assigned);
                }
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    self.scan_expr(cond, assigned);
                    let mut then_a = assigned.clone();
                    self.scan_stmts(then_body, &mut then_a);
                    let mut else_a = assigned.clone();
                    self.scan_stmts(else_body, &mut else_a);
                    for k in then_a.intersection(&else_a) {
                        assigned.insert(k.clone());
                    }
                }
                Stmt::While { cond, body } => {
                    self.scan_expr(cond, assigned);
                    let mut loop_a = assigned.clone();
                    self.scan_stmts(body, &mut loop_a);
                }
                Stmt::Raise(e) | Stmt::Expr(e) => self.scan_expr(e, assigned),
                Stmt::Return(Some(e)) => self.scan_expr(e, assigned),
                Stmt::Return(None) | Stmt::Break | Stmt::Next => {}
            }
        }
    }
}

pub(super) fn compute_known_int_locals(
    stmts: &[Stmt],
    params: &[ParamSpec],
    kw_params: &[KwParamSpec],
    block_param: Option<&str>,
    boxed_vars: &HashSet<String>,
) -> HashSet<String> {
    let mut excluded = boxed_vars.clone();
    excluded.insert("self".to_string());
    for p in params {
        excluded.insert(p.name.clone());
    }
    for kp in kw_params {
        excluded.insert(kp.name.clone());
    }
    if let Some(bp) = block_param {
        excluded.insert(bp.to_string());
    }

    let mut scanner = KnownIntScan {
        excluded: &excluded,
        bad: HashSet::new(),
        assigns: Vec::new(),
    };
    let mut assigned = HashSet::new();
    scanner.scan_stmts(stmts, &mut assigned);

    let mut known: HashSet<String> = scanner
        .assigns
        .iter()
        .map(|(n, _, _)| n.clone())
        .filter(|n| !excluded.contains(n) && !scanner.bad.contains(n))
        .collect();

    loop {
        let prev = known.clone();
        known.retain(|cand| {
            scanner.assigns.iter().all(|(name, rhs, compound_op)| {
                if name != cand {
                    return true;
                }
                let op_ok = compound_op.is_none_or(|op| {
                    matches!(
                        op,
                        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
                    )
                });
                op_ok && expr_is_known_int_static(rhs, &prev)
            })
        });
        if known.len() == prev.len() {
            break;
        }
    }

    known
}

pub(super) fn resolve_program_classes(
    prog: &mut Program,
) -> Result<HashMap<String, Vec<String>>, RubyFrontendError> {
    let mut module_map = HashMap::new();
    for m in &prog.modules {
        if module_map.insert(m.name.clone(), m).is_some() {
            return Err(RubyFrontendError::new(format!(
                "duplicate module '{}'",
                m.name
            )));
        }
    }
    let mut class_map = HashMap::new();
    for c in &prog.classes {
        if class_map.insert(c.name.clone(), c).is_some() {
            return Err(RubyFrontendError::new(format!(
                "duplicate class '{}'",
                c.name
            )));
        }
    }
    let mut visiting = HashSet::new();
    let mut resolved = HashMap::new();
    let mut ancestors = HashMap::new();
    let names: Vec<String> = prog.classes.iter().map(|c| c.name.clone()).collect();
    for name in &names {
        let _ = flatten_class_methods(
            name,
            &class_map,
            &module_map,
            &mut visiting,
            &mut resolved,
            &mut ancestors,
        )?;
    }
    for c in &mut prog.classes {
        if let Some(methods) = resolved.remove(&c.name) {
            c.methods = methods;
        }
    }
    Ok(ancestors)
}

pub(super) fn compute_program_salt(
    prog: &Program,
    class_shapes: &HashMap<String, ClassShapeLayout>,
    class_ancestors: &HashMap<String, Vec<String>>,
) -> Vec<u8> {
    let mut syms = Vec::new();
    let mut out = Vec::new();
    for builtin in [
        "Object",
        "Numeric",
        "Integer",
        "Float",
        "String",
        "Array",
        "Hash",
        "Symbol",
        "NilClass",
        "TrueClass",
        "FalseClass",
        "Proc",
        "Range",
        "Actor",
    ] {
        syms.push((builtin.to_string(), intern_symbol(builtin)));
    }
    for m in &prog.modules {
        syms.push((m.name.clone(), intern_symbol(&m.name)));
        for fn_def in &m.methods {
            if fn_def.name.starts_with("self.") {
                collect_symbols_in_fn(fn_def, &mut syms);
            }
        }
    }
    for c in &prog.classes {
        syms.push((c.name.clone(), intern_symbol(&c.name)));
        if let Some(shape) = class_shapes.get(&c.name) {
            out.extend_from_slice(&shape.shape_id.to_le_bytes());
            for &fsym in &shape.field_syms {
                out.extend_from_slice(&fsym.to_le_bytes());
            }
        }
        if let Some(anc) = class_ancestors.get(&c.name) {
            out.extend_from_slice(&(anc.len() as u32).to_le_bytes());
            for a in anc {
                out.extend_from_slice(&intern_symbol(a).to_le_bytes());
            }
        }
        for m in &c.methods {
            collect_symbols_in_fn(m, &mut syms);
        }
    }
    for f in &prog.functions {
        collect_symbols_in_fn(f, &mut syms);
    }
    collect_symbols_in_stmts(&prog.top_level, &mut syms);

    out.reserve(syms.len() * 8);
    for (_, id) in syms {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

#[derive(Clone, Debug)]
pub(super) struct FnSig {
    pub(super) slot: SlotId,
    pub(super) params: Vec<ParamSpec>,
    pub(super) has_rest: bool,
    pub(super) kw_params: Vec<KwParamSpec>,
    pub(super) has_kw_rest: bool,
    pub(super) is_coroutine: bool,
}

impl FnSig {
    pub(super) fn min_args(&self) -> usize {
        self.params
            .iter()
            .take_while(|p| p.default.is_none())
            .count()
    }
    pub(super) fn max_args(&self) -> usize {
        self.params.len()
    }
    pub(super) fn accepts_call(&self, pos_count: usize, kw_names: &[&str]) -> bool {
        if self.has_rest {
            if pos_count < self.min_args() {
                return false;
            }
        } else if !self.kw_params.is_empty() || self.has_kw_rest {
            if pos_count < self.min_args() || pos_count > self.max_args() {
                return false;
            }
        } else if kw_names.is_empty() {
            return pos_count >= self.min_args() && pos_count <= self.max_args();
        } else {
            let eff = pos_count + 1;
            return eff >= self.min_args() && eff <= self.max_args();
        }
        if !self.kw_params.is_empty() || self.has_kw_rest {
            for (i, &k) in kw_names.iter().enumerate() {
                if k == "**" {
                    continue;
                }
                if kw_names[..i].contains(&k) {
                    return false;
                }
                if !self.has_kw_rest && !self.kw_params.iter().any(|kp| kp.name == k) {
                    return false;
                }
            }
            for kp in &self.kw_params {
                if kp.default.is_none()
                    && !kw_names.contains(&kp.name.as_str())
                    && !kw_names.contains(&"**")
                {
                    return false;
                }
            }
        }
        true
    }
}

#[derive(Clone, Debug)]
pub(super) struct ClosurePlan {
    pub(super) id: usize,
    pub(super) params: Vec<ParamSpec>,
    pub(super) rest_param: Option<String>,
    pub(super) kw_rest_param: Option<String>,
    pub(super) body: Vec<Stmt>,
    pub(super) current_class: Option<String>,
    pub(super) in_class_method: bool,
    pub(super) captures: Vec<String>,
    pub(super) boxed_vars: HashSet<String>,
}

struct ScopeFrame {
    is_closure: bool,
    current_class: Option<String>,
    in_class_method: bool,
    owned_vars: HashSet<String>,
    boxed_vars: HashSet<String>,
    captures: Vec<String>,
}

fn stmts_contain_closure(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_contains_closure)
}

fn stmt_contains_closure(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Assign { value, .. }
        | Stmt::CompoundAssign { value, .. }
        | Stmt::OrAssign { value, .. }
        | Stmt::AndAssign { value, .. }
        | Stmt::IvarAssign { value, .. }
        | Stmt::IvarCompoundAssign { value, .. }
        | Stmt::IvarOrAssign { value, .. }
        | Stmt::IvarAndAssign { value, .. }
        | Stmt::Raise(value)
        | Stmt::Return(Some(value))
        | Stmt::Expr(value) => expr_contains_closure(value),
        Stmt::MultiAssign { values, .. } => values.iter().any(expr_contains_closure),
        Stmt::IndexAssign { target, key, value }
        | Stmt::IndexOrAssign { target, key, value }
        | Stmt::IndexAndAssign { target, key, value } => {
            expr_contains_closure(target)
                || expr_contains_closure(key)
                || expr_contains_closure(value)
        }
        Stmt::AttrOrAssign {
            receiver, value, ..
        }
        | Stmt::AttrAndAssign {
            receiver, value, ..
        } => expr_contains_closure(receiver) || expr_contains_closure(value),
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            expr_contains_closure(cond)
                || stmts_contain_closure(then_body)
                || stmts_contain_closure(else_body)
        }
        Stmt::While { cond, body } => expr_contains_closure(cond) || stmts_contain_closure(body),
        Stmt::Break | Stmt::Next | Stmt::Return(None) => false,
    }
}

fn expr_contains_closure(expr: &Expr) -> bool {
    match expr {
        Expr::Lambda { .. } => true,
        Expr::Array(items) | Expr::Yield(items) => items.iter().any(expr_contains_closure),
        Expr::Hash(entries) => entries
            .iter()
            .any(|(k, v)| expr_contains_closure(k) || expr_contains_closure(v)),
        Expr::Unary(_, e) => expr_contains_closure(e),
        Expr::Binary(_, l, r) | Expr::Index(l, r) => {
            expr_contains_closure(l) || expr_contains_closure(r)
        }
        Expr::Range { start, end, .. } => {
            expr_contains_closure(start) || expr_contains_closure(end)
        }
        Expr::Splat(inner) | Expr::DoubleSplat(inner) => expr_contains_closure(inner),
        Expr::Regex { .. } => false,
        Expr::Call {
            args,
            kw_args,
            block,
            block_arg,
            ..
        } => {
            args.iter().any(expr_contains_closure)
                || kw_args.iter().any(|(_, v)| expr_contains_closure(v))
                || block.is_some()
                || block_arg.as_deref().is_some_and(expr_contains_closure)
        }
        Expr::MethodCall {
            receiver,
            args,
            kw_args,
            block,
            block_arg,
            ..
        }
        | Expr::SafeCall {
            receiver,
            args,
            kw_args,
            block,
            block_arg,
            ..
        } => {
            expr_contains_closure(receiver)
                || args.iter().any(expr_contains_closure)
                || kw_args.iter().any(|(_, v)| expr_contains_closure(v))
                || block
                    .as_ref()
                    .is_some_and(|b| stmts_contain_closure(&b.body))
                || block_arg.as_deref().is_some_and(expr_contains_closure)
        }
        Expr::Super {
            explicit_args,
            kw_args,
            block,
            block_arg,
        } => {
            explicit_args
                .as_ref()
                .is_some_and(|args| args.iter().any(expr_contains_closure))
                || kw_args.iter().any(|(_, v)| expr_contains_closure(v))
                || block.is_some()
                || block_arg.as_deref().is_some_and(expr_contains_closure)
        }
        Expr::NewObject { args, kw_args, .. } => {
            args.iter().any(expr_contains_closure)
                || kw_args.iter().any(|(_, v)| expr_contains_closure(v))
        }
        Expr::If {
            cond,
            then_body,
            else_body,
        } => {
            expr_contains_closure(cond)
                || stmts_contain_closure(then_body)
                || stmts_contain_closure(else_body)
        }
        Expr::Case {
            subject,
            whens,
            else_body,
        } => {
            expr_contains_closure(subject)
                || whens.iter().any(|(pats, b)| {
                    pats.iter().any(expr_contains_closure) || stmts_contain_closure(b)
                })
                || stmts_contain_closure(else_body)
        }
        Expr::Begin {
            body,
            rescue_body,
            ensure_body,
            ..
        } => {
            stmts_contain_closure(body)
                || stmts_contain_closure(rescue_body)
                || stmts_contain_closure(ensure_body)
        }
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Sym(_)
        | Expr::Const(_)
        | Expr::Str(_)
        | Expr::Var(_)
        | Expr::Ivar(_)
        | Expr::SelfRef
        | Expr::BlockGiven => false,
        Expr::Defined(inner) => expr_contains_closure(inner),
        Expr::IndexCompoundAssign {
            target, key, value, ..
        } => {
            expr_contains_closure(target)
                || expr_contains_closure(key)
                || expr_contains_closure(value)
        }
    }
}

pub(super) fn should_inline_iter_block(
    method: &str,
    args: &[Expr],
    kw_args: &[(String, Expr)],
    block: &Block,
    block_arg: Option<&Expr>,
) -> bool {
    if method == "downto" && args.len() == 1 && kw_args.is_empty() && block_arg.is_none() {
        return true;
    }
    block_arg.is_none()
        && args.is_empty()
        && kw_args.is_empty()
        && matches!(method, "each" | "map" | "select" | "times")
        && block.params.len() <= 1
        && block.params.first().is_none_or(|p| p.default.is_none())
        && !stmts_contain_closure(&block.body)
        && !stmts_contain_receive(&block.body)
}


fn pre_collect_assigned_in_expr(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::Array(items) | Expr::Yield(items) => {
            for e in items {
                pre_collect_assigned_in_expr(e, out);
            }
        }
        Expr::Hash(entries) => {
            for (k, v) in entries {
                pre_collect_assigned_in_expr(k, out);
                pre_collect_assigned_in_expr(v, out);
            }
        }
        Expr::Unary(_, e) => pre_collect_assigned_in_expr(e, out),
        Expr::Binary(_, l, r) | Expr::Index(l, r) => {
            pre_collect_assigned_in_expr(l, out);
            pre_collect_assigned_in_expr(r, out);
        }
        Expr::Range { start, end, .. } => {
            pre_collect_assigned_in_expr(start, out);
            pre_collect_assigned_in_expr(end, out);
        }
        Expr::Splat(inner) | Expr::DoubleSplat(inner) => {
            pre_collect_assigned_in_expr(inner, out);
        }
        Expr::Regex { .. } => {}
        Expr::Call {
            args,
            kw_args,
            block_arg,
            ..
        } => {
            for a in args {
                pre_collect_assigned_in_expr(a, out);
            }
            for (_, v) in kw_args {
                pre_collect_assigned_in_expr(v, out);
            }
            if let Some(ba) = block_arg {
                pre_collect_assigned_in_expr(ba, out);
            }
        }
        Expr::MethodCall {
            receiver,
            method,
            args,
            kw_args,
            block,
            block_arg,
        } => {
            pre_collect_assigned_in_expr(receiver, out);
            for a in args {
                pre_collect_assigned_in_expr(a, out);
            }
            for (_, v) in kw_args {
                pre_collect_assigned_in_expr(v, out);
            }
            if let Some(blk) = block {
                if should_inline_iter_block(method, args, kw_args, blk, block_arg.as_deref()) {
                    pre_collect_assigned_in_stmts(&blk.body, out);
                }
            }
            if let Some(ba) = block_arg {
                pre_collect_assigned_in_expr(ba, out);
            }
        }
        Expr::SafeCall {
            receiver,
            args,
            kw_args,
            block_arg,
            ..
        } => {
            pre_collect_assigned_in_expr(receiver, out);
            for a in args {
                pre_collect_assigned_in_expr(a, out);
            }
            for (_, v) in kw_args {
                pre_collect_assigned_in_expr(v, out);
            }
            if let Some(ba) = block_arg {
                pre_collect_assigned_in_expr(ba, out);
            }
        }
        Expr::Super {
            explicit_args,
            kw_args,
            block_arg,
            ..
        } => {
            if let Some(args) = explicit_args {
                for a in args {
                    pre_collect_assigned_in_expr(a, out);
                }
            }
            for (_, v) in kw_args {
                pre_collect_assigned_in_expr(v, out);
            }
            if let Some(ba) = block_arg {
                pre_collect_assigned_in_expr(ba, out);
            }
        }
        Expr::NewObject { args, kw_args, .. } => {
            for a in args {
                pre_collect_assigned_in_expr(a, out);
            }
            for (_, v) in kw_args {
                pre_collect_assigned_in_expr(v, out);
            }
        }
        Expr::If {
            cond,
            then_body,
            else_body,
        } => {
            pre_collect_assigned_in_expr(cond, out);
            pre_collect_assigned_in_stmts(then_body, out);
            pre_collect_assigned_in_stmts(else_body, out);
        }
        Expr::Case {
            subject,
            whens,
            else_body,
        } => {
            pre_collect_assigned_in_expr(subject, out);
            for (pats, body) in whens {
                for p in pats {
                    pre_collect_assigned_in_expr(p, out);
                }
                pre_collect_assigned_in_stmts(body, out);
            }
            pre_collect_assigned_in_stmts(else_body, out);
        }
        Expr::Begin {
            body,
            rescue_var,
            rescue_body,
            ensure_body,
        } => {
            pre_collect_assigned_in_stmts(body, out);
            if let Some(rv) = rescue_var {
                out.insert(rv.clone());
            }
            pre_collect_assigned_in_stmts(rescue_body, out);
            pre_collect_assigned_in_stmts(ensure_body, out);
        }
        Expr::Lambda { .. }
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Sym(_)
        | Expr::Const(_)
        | Expr::Str(_)
        | Expr::Var(_)
        | Expr::Ivar(_)
        | Expr::SelfRef
        | Expr::BlockGiven => {}
        Expr::Defined(inner) => pre_collect_assigned_in_expr(inner, out),
        Expr::IndexCompoundAssign {
            target, key, value, ..
        } => {
            pre_collect_assigned_in_expr(target, out);
            pre_collect_assigned_in_expr(key, out);
            pre_collect_assigned_in_expr(value, out);
        }
    }
}

fn pre_collect_assigned_in_stmts(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Assign { name, value }
            | Stmt::CompoundAssign { name, value, .. }
            | Stmt::OrAssign { name, value }
            | Stmt::AndAssign { name, value } => {
                out.insert(name.clone());
                pre_collect_assigned_in_expr(value, out);
            }
            Stmt::MultiAssign { targets, values } => {
                for t in targets {
                    if let AssignTarget::Local(n) | AssignTarget::SplatLocal(n) = t {
                        out.insert(n.clone());
                    }
                }
                for v in values {
                    pre_collect_assigned_in_expr(v, out);
                }
            }
            Stmt::IvarAssign { value, .. }
            | Stmt::IvarCompoundAssign { value, .. }
            | Stmt::IvarOrAssign { value, .. }
            | Stmt::IvarAndAssign { value, .. }
            | Stmt::Raise(value)
            | Stmt::Return(Some(value))
            | Stmt::Expr(value) => pre_collect_assigned_in_expr(value, out),
            Stmt::IndexAssign { target, key, value }
            | Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                pre_collect_assigned_in_expr(target, out);
                pre_collect_assigned_in_expr(key, out);
                pre_collect_assigned_in_expr(value, out);
            }
            Stmt::AttrOrAssign {
                receiver, value, ..
            }
            | Stmt::AttrAndAssign {
                receiver, value, ..
            } => {
                pre_collect_assigned_in_expr(receiver, out);
                pre_collect_assigned_in_expr(value, out);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                pre_collect_assigned_in_expr(cond, out);
                pre_collect_assigned_in_stmts(then_body, out);
                pre_collect_assigned_in_stmts(else_body, out);
            }
            Stmt::While { cond, body } => {
                pre_collect_assigned_in_expr(cond, out);
                pre_collect_assigned_in_stmts(body, out);
            }
            Stmt::Break | Stmt::Next | Stmt::Return(None) => {}
        }
    }
}

struct ClosureAnalyzer<'a> {
    class_methods: &'a HashSet<(String, String)>,
    scopes: Vec<ScopeFrame>,
    closures: Vec<ClosurePlan>,
}

impl<'a> ClosureAnalyzer<'a> {
    fn is_owned_in_ancestor(&self, name: &str) -> Option<usize> {
        let len = self.scopes.len();
        if len <= 1 {
            return None;
        }
        if self.scopes[len - 1].owned_vars.contains(name) {
            return None;
        }
        for idx in (0..len - 1).rev() {
            if self.scopes[idx].owned_vars.contains(name) {
                return Some(idx);
            }
        }
        None
    }

    fn note_var_use(&mut self, name: &str) {
        if let Some(owner_idx) = self.is_owned_in_ancestor(name) {
            if name != "self" {
                self.scopes[owner_idx].boxed_vars.insert(name.to_string());
            }
            for s in &mut self.scopes[owner_idx + 1..] {
                if !s.captures.iter().any(|c| c == name) {
                    s.captures.push(name.to_string());
                }
            }
        }
    }

    fn note_self_use(&mut self) {
        self.note_var_use("self");
    }

    fn analyze_stmts(&mut self, stmts: &mut [Stmt]) {
        for s in stmts {
            self.analyze_stmt(s);
        }
    }

    fn analyze_stmt(&mut self, stmt: &mut Stmt) {
        match stmt {
            Stmt::Assign { name, value }
            | Stmt::CompoundAssign { name, value, .. }
            | Stmt::OrAssign { name, value }
            | Stmt::AndAssign { name, value } => {
                self.analyze_expr(value);
                if self.is_owned_in_ancestor(name).is_some() {
                    self.note_var_use(name);
                } else {
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .owned_vars
                        .insert(name.clone());
                }
            }
            Stmt::MultiAssign { targets, values } => {
                for v in values {
                    self.analyze_expr(v);
                }
                for t in targets {
                    match t {
                        AssignTarget::Local(name) | AssignTarget::SplatLocal(name) => {
                            if self.is_owned_in_ancestor(name).is_some() {
                                self.note_var_use(name);
                            } else {
                                self.scopes
                                    .last_mut()
                                    .unwrap()
                                    .owned_vars
                                    .insert(name.clone());
                            }
                        }
                        AssignTarget::Ivar(_) | AssignTarget::SplatIvar(_) => self.note_self_use(),
                        AssignTarget::Discard | AssignTarget::SplatDiscard => {}
                    }
                }
            }
            Stmt::IvarAssign { value, .. }
            | Stmt::IvarCompoundAssign { value, .. }
            | Stmt::IvarOrAssign { value, .. }
            | Stmt::IvarAndAssign { value, .. } => {
                self.note_self_use();
                self.analyze_expr(value);
            }
            Stmt::IndexAssign { target, key, value }
            | Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                self.analyze_expr(target);
                self.analyze_expr(key);
                self.analyze_expr(value);
            }
            Stmt::AttrOrAssign {
                receiver, value, ..
            }
            | Stmt::AttrAndAssign {
                receiver, value, ..
            } => {
                self.analyze_expr(receiver);
                self.analyze_expr(value);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                self.analyze_expr(cond);
                self.analyze_stmts(then_body);
                self.analyze_stmts(else_body);
            }
            Stmt::While { cond, body } => {
                self.analyze_expr(cond);
                self.analyze_stmts(body);
            }
            Stmt::Raise(e) | Stmt::Return(Some(e)) | Stmt::Expr(e) => self.analyze_expr(e),
            Stmt::Break | Stmt::Next | Stmt::Return(None) => {}
        }
    }

    fn analyze_closure(
        &mut self,
        params: &mut [ParamSpec],
        rest_param: Option<String>,
        kw_rest_param: Option<String>,
        body: &mut [Stmt],
    ) -> usize {
        for p in params.iter_mut() {
            if let Some(d) = &mut p.default {
                self.analyze_expr(d);
            }
        }
        let current_class = self.scopes.last().and_then(|s| s.current_class.clone());
        let in_class_method = self.scopes.last().is_some_and(|s| s.in_class_method);
        let mut owned = HashSet::new();
        for p in params.iter() {
            owned.insert(p.name.clone());
        }
        if let Some(r) = &rest_param {
            owned.insert(r.clone());
        }
        if let Some(k) = &kw_rest_param {
            owned.insert(k.clone());
        }
        let mut assigned = HashSet::new();
        pre_collect_assigned_in_stmts(body, &mut assigned);
        let ancestor_owned: HashSet<String> = self
            .scopes
            .iter()
            .flat_map(|s| s.owned_vars.iter().cloned())
            .collect();
        for v in assigned {
            if !ancestor_owned.contains(&v) {
                owned.insert(v);
            }
        }

        let cid = self.closures.len();
        self.closures.push(ClosurePlan {
            id: cid,
            params: Vec::new(),
            rest_param: None,
            kw_rest_param: None,
            body: Vec::new(),
            current_class: current_class.clone(),
            in_class_method,
            captures: Vec::new(),
            boxed_vars: HashSet::new(),
        });
        self.scopes.push(ScopeFrame {
            is_closure: true,
            current_class,
            in_class_method,
            owned_vars: owned,
            boxed_vars: HashSet::new(),
            captures: Vec::new(),
        });
        self.analyze_stmts(body);
        let frame = self.scopes.pop().unwrap();
        let plan = &mut self.closures[cid];
        plan.params = params.to_vec();
        plan.rest_param = rest_param;
        plan.kw_rest_param = kw_rest_param;
        plan.body = body.to_vec();
        plan.captures = frame.captures;
        plan.boxed_vars = frame.boxed_vars;
        cid
    }

    fn analyze_expr(&mut self, expr: &mut Expr) {
        match expr {
            Expr::SelfRef | Expr::Ivar(_) => self.note_self_use(),
            Expr::Var(name) => {
                if self.is_owned_in_ancestor(name).is_some() {
                    self.note_var_use(name);
                } else if !self.scopes.last().unwrap().owned_vars.contains(name) {
                    if let Some(cls) = self.scopes.last().and_then(|s| s.current_class.clone()) {
                        let in_cls_m = self.scopes.last().is_some_and(|s| s.in_class_method);
                        let key = if in_cls_m {
                            format!("self.{name}")
                        } else {
                            name.clone()
                        };
                        if self.class_methods.contains(&(cls, key)) {
                            self.note_self_use();
                        }
                    }
                }
            }
            Expr::Array(items) | Expr::Yield(items) => {
                for item in items {
                    self.analyze_expr(item);
                }
            }
            Expr::Hash(entries) => {
                for (k, v) in entries {
                    self.analyze_expr(k);
                    self.analyze_expr(v);
                }
            }
            Expr::Unary(_, e) => self.analyze_expr(e),
            Expr::Binary(_, l, r) | Expr::Index(l, r) => {
                self.analyze_expr(l);
                self.analyze_expr(r);
            }
            Expr::Range { start, end, .. } => {
                self.analyze_expr(start);
                self.analyze_expr(end);
            }
            Expr::Splat(inner) | Expr::DoubleSplat(inner) => {
                self.analyze_expr(inner);
            }
            Expr::Regex { .. } => {}
            Expr::Call {
                name,
                args,
                kw_args,
                block,
                block_arg,
            } => {
                if let Some(cls) = self.scopes.last().and_then(|s| s.current_class.clone()) {
                    let in_cls_m = self.scopes.last().is_some_and(|s| s.in_class_method);
                    let key = if in_cls_m {
                        format!("self.{name}")
                    } else {
                        name.clone()
                    };
                    if self.class_methods.contains(&(cls, key)) {
                        self.note_self_use();
                    }
                }
                for a in args {
                    self.analyze_expr(a);
                }
                for (_, v) in kw_args {
                    self.analyze_expr(v);
                }
                if let Some(ba) = block_arg {
                    self.analyze_expr(ba);
                }
                if let Some(blk) = block {
                    let cid = self.analyze_closure(
                        &mut blk.params,
                        blk.rest_param.clone(),
                        None,
                        &mut blk.body,
                    );
                    blk.closure_id = Some(cid);
                }
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
                kw_args,
                block,
                block_arg,
            } => {
                self.analyze_expr(receiver);
                for a in args.iter_mut() {
                    self.analyze_expr(a);
                }
                for (_, v) in kw_args.iter_mut() {
                    self.analyze_expr(v);
                }
                if let Some(ba) = block_arg {
                    self.analyze_expr(ba);
                }
                if let Some(blk) = block {
                    if should_inline_iter_block(method, args, kw_args, blk, block_arg.as_deref()) {
                        let inline_param = blk.params.first().map(|p| p.name.clone());
                        let prev = inline_param.as_ref().map(|p| {
                            let scope = self.scopes.last_mut().unwrap();
                            let had = scope.owned_vars.contains(p);
                            scope.owned_vars.insert(p.clone());
                            (p.clone(), had)
                        });
                        self.analyze_stmts(&mut blk.body);
                        if let Some((p, had)) = prev {
                            if !had {
                                self.scopes.last_mut().unwrap().owned_vars.remove(&p);
                            }
                        }
                    } else {
                        let cid = self.analyze_closure(
                            &mut blk.params,
                            blk.rest_param.clone(),
                            None,
                            &mut blk.body,
                        );
                        blk.closure_id = Some(cid);
                    }
                }
            }
            Expr::SafeCall {
                receiver,
                args,
                kw_args,
                block,
                block_arg,
                ..
            } => {
                self.analyze_expr(receiver);
                for a in args.iter_mut() {
                    self.analyze_expr(a);
                }
                for (_, v) in kw_args.iter_mut() {
                    self.analyze_expr(v);
                }
                if let Some(ba) = block_arg {
                    self.analyze_expr(ba);
                }
                if let Some(blk) = block {
                    let cid = self.analyze_closure(
                        &mut blk.params,
                        blk.rest_param.clone(),
                        None,
                        &mut blk.body,
                    );
                    blk.closure_id = Some(cid);
                }
            }
            Expr::Super {
                explicit_args,
                kw_args,
                block,
                block_arg,
            } => {
                self.note_self_use();
                if let Some(args) = explicit_args {
                    for a in args.iter_mut() {
                        self.analyze_expr(a);
                    }
                }
                for (_, v) in kw_args.iter_mut() {
                    self.analyze_expr(v);
                }
                if let Some(ba) = block_arg {
                    self.analyze_expr(ba);
                }
                if let Some(blk) = block {
                    let cid = self.analyze_closure(
                        &mut blk.params,
                        blk.rest_param.clone(),
                        None,
                        &mut blk.body,
                    );
                    blk.closure_id = Some(cid);
                }
            }
            Expr::Lambda {
                params,
                rest_param,
                kw_rest_param,
                body,
                closure_id,
            } => {
                let cid = self.analyze_closure(
                    params,
                    rest_param.clone(),
                    kw_rest_param.clone(),
                    body,
                );
                *closure_id = cid;
            }
            Expr::NewObject { args, kw_args, .. } => {
                for a in args {
                    self.analyze_expr(a);
                }
                for (_, v) in kw_args {
                    self.analyze_expr(v);
                }
            }
            Expr::If {
                cond,
                then_body,
                else_body,
            } => {
                self.analyze_expr(cond);
                self.analyze_stmts(then_body);
                self.analyze_stmts(else_body);
            }
            Expr::Case {
                subject,
                whens,
                else_body,
            } => {
                self.analyze_expr(subject);
                for (pats, body) in whens {
                    for p in pats {
                        self.analyze_expr(p);
                    }
                    self.analyze_stmts(body);
                }
                self.analyze_stmts(else_body);
            }
            Expr::Begin {
                body,
                rescue_var,
                rescue_body,
                ensure_body,
            } => {
                self.analyze_stmts(body);
                if let Some(rv) = rescue_var {
                    if self.is_owned_in_ancestor(rv).is_some() {
                        self.note_var_use(rv);
                    } else {
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .owned_vars
                            .insert(rv.clone());
                    }
                }
                self.analyze_stmts(rescue_body);
                self.analyze_stmts(ensure_body);
            }
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Bool(_)
            | Expr::Nil
            | Expr::Sym(_)
            | Expr::Const(_)
            | Expr::Str(_)
            | Expr::BlockGiven => {}
            Expr::Defined(inner) => self.analyze_expr(inner),
            Expr::IndexCompoundAssign {
                target, key, value, ..
            } => {
                self.analyze_expr(target);
                self.analyze_expr(key);
                self.analyze_expr(value);
            }
        }
        let _ = self.scopes.last().map(|s| s.is_closure);
    }

    fn run_scope(
        &mut self,
        current_class: Option<String>,
        in_class_method: bool,
        params: &mut [ParamSpec],
        rest_param: Option<&str>,
        kw_params: &mut [KwParamSpec],
        kw_rest_param: Option<&str>,
        block_param: Option<&str>,
        body: &mut [Stmt],
    ) -> HashSet<String> {
        let mut owned = HashSet::new();
        if current_class.is_some() {
            owned.insert("self".to_string());
        }
        for p in params.iter() {
            owned.insert(p.name.clone());
        }
        if let Some(rp) = rest_param {
            owned.insert(rp.to_string());
        }
        for kp in kw_params.iter() {
            owned.insert(kp.name.clone());
        }
        if let Some(krp) = kw_rest_param {
            owned.insert(krp.to_string());
        }
        if let Some(bp) = block_param {
            owned.insert(bp.to_string());
        }
        pre_collect_assigned_in_stmts(body, &mut owned);
        self.scopes.push(ScopeFrame {
            is_closure: false,
            current_class,
            in_class_method,
            owned_vars: owned,
            boxed_vars: HashSet::new(),
            captures: Vec::new(),
        });
        for p in params.iter_mut() {
            if let Some(d) = &mut p.default {
                self.analyze_expr(d);
            }
        }
        for kp in kw_params.iter_mut() {
            if let Some(d) = &mut kp.default {
                self.analyze_expr(d);
            }
        }
        self.analyze_stmts(body);
        self.scopes.pop().unwrap().boxed_vars
    }
}

pub(super) struct ClosureAnalysis {
    pub(super) closures: Vec<ClosurePlan>,
    pub(super) class_boxed: HashMap<(String, String), HashSet<String>>,
    pub(super) fn_boxed: HashMap<String, HashSet<String>>,
    pub(super) top_boxed: HashSet<String>,
}

pub(super) fn assign_and_analyze_closures(prog: &mut Program) -> ClosureAnalysis {
    let mut class_methods = HashSet::new();
    for c in &prog.classes {
        for m in &c.methods {
            class_methods.insert((c.name.clone(), m.name.clone()));
        }
    }
    for md in &prog.modules {
        for m in &md.methods {
            if m.name.starts_with("self.") {
                class_methods.insert((md.name.clone(), m.name.clone()));
            }
        }
    }
    let mut analyzer = ClosureAnalyzer {
        class_methods: &class_methods,
        scopes: Vec::new(),
        closures: Vec::new(),
    };
    let mut class_boxed = HashMap::new();
    for c in &mut prog.classes {
        for m in &mut c.methods {
            let boxed = analyzer.run_scope(
                Some(c.name.clone()),
                is_class_method_name(&m.name),
                &mut m.params,
                m.rest_param.as_deref(),
                &mut m.kw_params,
                m.kw_rest_param.as_deref(),
                m.block_param.as_deref(),
                &mut m.body,
            );
            class_boxed.insert((c.name.clone(), m.name.clone()), boxed);
        }
    }
    for md in &mut prog.modules {
        for m in &mut md.methods {
            if m.name.starts_with("self.") {
                let boxed = analyzer.run_scope(
                    Some(md.name.clone()),
                    true,
                    &mut m.params,
                    m.rest_param.as_deref(),
                    &mut m.kw_params,
                    m.kw_rest_param.as_deref(),
                    m.block_param.as_deref(),
                    &mut m.body,
                );
                class_boxed.insert((md.name.clone(), m.name.clone()), boxed);
            }
        }
    }
    let mut fn_boxed = HashMap::new();
    for f in &mut prog.functions {
        let boxed = analyzer.run_scope(
            None,
            false,
            &mut f.params,
            f.rest_param.as_deref(),
            &mut f.kw_params,
            f.kw_rest_param.as_deref(),
            f.block_param.as_deref(),
            &mut f.body,
        );
        fn_boxed.insert(f.name.clone(), boxed);
    }
    let top_boxed = if !prog.top_level.is_empty() {
        analyzer.run_scope(
            None,
            false,
            &mut [],
            None,
            &mut [],
            None,
            None,
            &mut prog.top_level,
        )
    } else {
        HashSet::new()
    };
    ClosureAnalysis {
        closures: analyzer.closures,
        class_boxed,
        fn_boxed,
        top_boxed,
    }
}

pub(super) struct SlotLayout {
    pub(super) slot_names: Vec<String>,
    pub(super) slot_ids: Vec<SlotId>,
    pub(super) slot_map: BTreeMap<String, SlotId>,
    pub(super) next_slot_id: SlotId,
    pub(super) fn_sigs: HashMap<String, FnSig>,
    pub(super) class_sigs: HashMap<(String, String), FnSig>,
    pub(super) class_shapes: HashMap<String, ClassShapeLayout>,
    pub(super) class_fields: BTreeMap<String, Vec<String>>,
    pub(super) class_ancestors: HashMap<String, Vec<String>>,
    pub(super) method_dispatch: HashMap<String, Vec<(u32, FnSig)>>,
    pub(super) entry_slot: SlotId,
    pub(super) closures: Vec<ClosurePlan>,
    pub(super) closure_slots: Vec<SlotId>,
    pub(super) class_boxed: HashMap<(String, String), HashSet<String>>,
    pub(super) fn_boxed: HashMap<String, HashSet<String>>,
    pub(super) top_boxed: HashSet<String>,
    pub(super) constants: BTreeMap<String, Expr>,
}

fn alloc_persistent_slot(
    name: &str,
    slot_map: &mut BTreeMap<String, SlotId>,
    next_slot_id: &mut SlotId,
) -> SlotId {
    if let Some(&sid) = slot_map.get(name) {
        if sid >= *next_slot_id {
            *next_slot_id = sid.saturating_add(1);
        }
        return sid;
    }
    let sid = *next_slot_id;
    *next_slot_id = next_slot_id.saturating_add(1);
    slot_map.insert(name.to_string(), sid);
    sid
}

pub(super) fn build_slot_layout(
    prog: &Program,
    analysis: ClosureAnalysis,
    class_ancestors: HashMap<String, Vec<String>>,
    persistent_map: &BTreeMap<String, SlotId>,
    prev_next_slot_id: SlotId,
    prev_class_fields: &BTreeMap<String, Vec<String>>,
    external_fns: &BTreeMap<String, (SlotId, u8, u8)>,
    external_class_methods: &BTreeMap<(String, String), (SlotId, u8, u8)>,
    external_class_fields: &BTreeMap<String, Vec<String>>,
) -> Result<SlotLayout, RubyFrontendError> {
    let mut slot_names = Vec::new();
    let mut slot_ids = Vec::new();
    let mut slot_map = persistent_map.clone();
    let mut next_slot_id = prev_next_slot_id;
    for &sid in slot_map.values() {
        if sid >= next_slot_id {
            next_slot_id = sid.saturating_add(1);
        }
    }
    let mut fn_sigs = HashMap::new();
    let mut class_sigs = HashMap::new();
    let mut method_dispatch: HashMap<String, Vec<(u32, FnSig)>> = HashMap::new();

    for c in &prog.classes {
        let cls_sym = intern_symbol(&c.name);
        for m in &c.methods {
            let full = format!("{}#{}", c.name, m.name);
            let sid = alloc_persistent_slot(&full, &mut slot_map, &mut next_slot_id);
            slot_names.push(full);
            slot_ids.push(sid);
            let sig = FnSig {
                slot: sid,
                params: m.params.clone(),
                has_rest: m.rest_param.is_some(),
                kw_params: m.kw_params.clone(),
                has_kw_rest: m.kw_rest_param.is_some(),
                is_coroutine: stmts_contain_receive(&m.body),
            };
            class_sigs.insert((c.name.clone(), m.name.clone()), sig.clone());
            if !m.name.starts_with("__super_") && !is_class_method_name(&m.name) {
                method_dispatch
                    .entry(m.name.clone())
                    .or_default()
                    .push((cls_sym, sig));
            }
        }
    }

    for md in &prog.modules {
        for m in &md.methods {
            if !m.name.starts_with("self.") {
                continue;
            }
            let full = format!("{}#{}", md.name, m.name);
            let sid = alloc_persistent_slot(&full, &mut slot_map, &mut next_slot_id);
            slot_names.push(full);
            slot_ids.push(sid);
            let sig = FnSig {
                slot: sid,
                params: m.params.clone(),
                has_rest: m.rest_param.is_some(),
                kw_params: m.kw_params.clone(),
                has_kw_rest: m.kw_rest_param.is_some(),
                is_coroutine: stmts_contain_receive(&m.body),
            };
            class_sigs.insert((md.name.clone(), m.name.clone()), sig);
        }
    }

    for f in &prog.functions {
        if fn_sigs.contains_key(&f.name) {
            return Err(RubyFrontendError::new(format!(
                "duplicate top-level function '{}'",
                f.name
            )));
        }
        let sid = alloc_persistent_slot(&f.name, &mut slot_map, &mut next_slot_id);
        slot_names.push(f.name.clone());
        slot_ids.push(sid);
        fn_sigs.insert(
            f.name.clone(),
            FnSig {
                slot: sid,
                params: f.params.clone(),
                has_rest: f.rest_param.is_some(),
                kw_params: f.kw_params.clone(),
                has_kw_rest: f.kw_rest_param.is_some(),
                is_coroutine: stmts_contain_receive(&f.body),
            },
        );
    }

    for (ext_name, &(ext_sid, ext_arity, ext_min_arity)) in external_fns {
        if !fn_sigs.contains_key(ext_name) {
            let params = (0..ext_arity)
                .map(|i| ParamSpec {
                    name: format!("_p{i}"),
                    default: if i >= ext_min_arity {
                        Some(Expr::Nil)
                    } else {
                        None
                    },
                })
                .collect();
            fn_sigs.insert(
                ext_name.clone(),
                FnSig {
                    slot: ext_sid,
                    params,
                    has_rest: false,
                    kw_params: Vec::new(),
                    has_kw_rest: false,
                    is_coroutine: false,
                },
            );
        }
    }

    for ((cls, method), &(ext_sid, ext_arity, ext_min_arity)) in external_class_methods {
        let key = (cls.clone(), method.clone());
        if !class_sigs.contains_key(&key) {
            let params = (0..ext_arity)
                .map(|i| ParamSpec {
                    name: format!("_p{i}"),
                    default: if i >= ext_min_arity {
                        Some(Expr::Nil)
                    } else {
                        None
                    },
                })
                .collect();
            let sig = FnSig {
                slot: ext_sid,
                params,
                has_rest: false,
                kw_params: Vec::new(),
                has_kw_rest: false,
                is_coroutine: false,
            };
            class_sigs.insert(key, sig.clone());
            if !method.starts_with("__super_") && !is_class_method_name(method) {
                let cls_sym = intern_symbol(cls);
                method_dispatch
                    .entry(method.clone())
                    .or_default()
                    .push((cls_sym, sig));
            }
        }
    }

    let entry_slot = if !prog.top_level.is_empty() {
        let name = "__main__".to_string();
        let sid = alloc_persistent_slot(&name, &mut slot_map, &mut next_slot_id);
        slot_names.push(name);
        slot_ids.push(sid);
        sid
    } else if let Some(sig) = fn_sigs.get("main") {
        sig.slot
    } else if let Some(sig) = fn_sigs.values().next() {
        sig.slot
    } else if !slot_ids.is_empty() {
        slot_ids[0]
    } else {
        return Err(RubyFrontendError::new("empty Ruby program"));
    };

    let mut closure_slots = Vec::with_capacity(analysis.closures.len());
    for c in &analysis.closures {
        let name = format!("__closure_{}", c.id);
        let sid = alloc_persistent_slot(&name, &mut slot_map, &mut next_slot_id);
        slot_names.push(name);
        slot_ids.push(sid);
        closure_slots.push(sid);
    }

    let (mut class_shapes, mut class_fields) = compute_class_shapes(prog, prev_class_fields);
    for (ext_cls, ext_fields) in external_class_fields {
        if !class_shapes.contains_key(ext_cls) {
            let mut field_slots = HashMap::with_capacity(ext_fields.len());
            let mut field_syms = Vec::with_capacity(ext_fields.len());
            for (idx, iv) in ext_fields.iter().enumerate() {
                field_syms.push(intern_symbol(iv));
                field_slots.insert(iv.clone(), idx);
            }
            let shape_id = intern_shape(&field_syms);
            register_class_shape(intern_symbol(ext_cls), shape_id);
            class_shapes.insert(
                ext_cls.clone(),
                ClassShapeLayout {
                    shape_id,
                    field_slots,
                    field_syms,
                },
            );
            class_fields
                .entry(ext_cls.clone())
                .or_insert_with(|| ext_fields.clone());
        }
    }

    let mut constants: BTreeMap<String, Expr> = BTreeMap::new();
    for (k, v) in &prog.constants {
        constants.insert(k.clone(), v.clone());
    }
    for md in &prog.modules {
        for (k, v) in &md.constants {
            constants.insert(k.clone(), v.clone());
        }
    }
    for c in &prog.classes {
        for (k, v) in &c.constants {
            constants.insert(k.clone(), v.clone());
        }
    }

    Ok(SlotLayout {
        slot_names,
        slot_ids,
        slot_map,
        next_slot_id,
        fn_sigs,
        class_sigs,
        class_shapes,
        class_fields,
        class_ancestors,
        method_dispatch,
        entry_slot,
        closures: analysis.closures,
        closure_slots,
        class_boxed: analysis.class_boxed,
        fn_boxed: analysis.fn_boxed,
        top_boxed: analysis.top_boxed,
        constants,
    })
}
