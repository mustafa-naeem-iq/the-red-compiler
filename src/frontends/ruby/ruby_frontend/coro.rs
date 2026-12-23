use std::collections::BTreeSet;

use super::ast::{AssignTarget, BinOp, Expr, Program, Stmt, UnaryOp};

pub(super) fn stmts_contain_receive(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_contains_receive)
}

fn stmt_contains_receive(stmt: &Stmt) -> bool {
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
        | Stmt::Expr(value) => expr_contains_receive(value),
        Stmt::MultiAssign { values, .. } => values.iter().any(expr_contains_receive),
        Stmt::IndexAssign { target, key, value }
        | Stmt::IndexOrAssign { target, key, value }
        | Stmt::IndexAndAssign { target, key, value } => {
            expr_contains_receive(target)
                || expr_contains_receive(key)
                || expr_contains_receive(value)
        }
        Stmt::AttrOrAssign {
            receiver, value, ..
        }
        | Stmt::AttrAndAssign {
            receiver, value, ..
        } => expr_contains_receive(receiver) || expr_contains_receive(value),
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            expr_contains_receive(cond)
                || stmts_contain_receive(then_body)
                || stmts_contain_receive(else_body)
        }
        Stmt::While { cond, body } => expr_contains_receive(cond) || stmts_contain_receive(body),
        Stmt::Break | Stmt::Next | Stmt::Return(None) => false,
    }
}

fn expr_contains_receive(expr: &Expr) -> bool {
    match expr {
        Expr::Var(name) => name == "receive",
        Expr::Call {
            name,
            args,
            kw_args,
            block,
            block_arg,
        } => {
            (name == "receive" && kw_args.is_empty() && block.is_none() && block_arg.is_none())
                || args.iter().any(expr_contains_receive)
                || kw_args.iter().any(|(_, v)| expr_contains_receive(v))
                || block_arg.as_deref().is_some_and(expr_contains_receive)
        }
        Expr::Array(items) | Expr::Yield(items) => items.iter().any(expr_contains_receive),
        Expr::Hash(entries) => entries
            .iter()
            .any(|(k, v)| expr_contains_receive(k) || expr_contains_receive(v)),
        Expr::Unary(_, e) => expr_contains_receive(e),
        Expr::Binary(_, l, r) | Expr::Index(l, r) => {
            expr_contains_receive(l) || expr_contains_receive(r)
        }
        Expr::Range { start, end, .. } => {
            expr_contains_receive(start) || expr_contains_receive(end)
        }
        Expr::Splat(inner) | Expr::DoubleSplat(inner) => expr_contains_receive(inner),
        Expr::Regex { .. } => false,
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
            expr_contains_receive(receiver)
                || args.iter().any(expr_contains_receive)
                || kw_args.iter().any(|(_, v)| expr_contains_receive(v))
                || block_arg.as_deref().is_some_and(expr_contains_receive)
                || block
                    .as_ref()
                    .is_some_and(|b| b.closure_id.is_none() && stmts_contain_receive(&b.body))
        }
        Expr::Super {
            explicit_args,
            kw_args,
            block,
            block_arg,
        } => {
            explicit_args
                .as_ref()
                .is_some_and(|args| args.iter().any(expr_contains_receive))
                || kw_args.iter().any(|(_, v)| expr_contains_receive(v))
                || block_arg.as_deref().is_some_and(expr_contains_receive)
                || block
                    .as_ref()
                    .is_some_and(|b| b.closure_id.is_none() && stmts_contain_receive(&b.body))
        }
        Expr::NewObject { args, kw_args, .. } => {
            args.iter().any(expr_contains_receive)
                || kw_args.iter().any(|(_, v)| expr_contains_receive(v))
        }
        Expr::If {
            cond,
            then_body,
            else_body,
        } => {
            expr_contains_receive(cond)
                || stmts_contain_receive(then_body)
                || stmts_contain_receive(else_body)
        }
        Expr::Case {
            subject,
            whens,
            else_body,
        } => {
            expr_contains_receive(subject)
                || whens.iter().any(|(pats, b)| {
                    pats.iter().any(expr_contains_receive) || stmts_contain_receive(b)
                })
                || stmts_contain_receive(else_body)
        }
        Expr::Begin {
            body,
            rescue_body,
            ensure_body,
            ..
        } => {
            stmts_contain_receive(body)
                || stmts_contain_receive(rescue_body)
                || stmts_contain_receive(ensure_body)
        }
        Expr::Lambda { .. }
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Sym(_)
        | Expr::Const(_)
        | Expr::Str(_)
        | Expr::Ivar(_)
        | Expr::SelfRef
        | Expr::BlockGiven => false,
        Expr::Defined(inner) => expr_contains_receive(inner),
        Expr::IndexCompoundAssign {
            target, key, value, ..
        } => {
            expr_contains_receive(target)
                || expr_contains_receive(key)
                || expr_contains_receive(value)
        }
    }
}

fn is_direct_receive_call(expr: &Expr) -> bool {
    match expr {
        Expr::Var(name) => name == "receive",
        Expr::Call {
            name,
            args,
            kw_args,
            block: None,
            block_arg: None,
        } if name == "receive" && kw_args.is_empty() => !args.iter().any(expr_contains_receive),
        _ => false,
    }
}

pub(super) fn collect_all_locals_in_expr(expr: &Expr, out: &mut BTreeSet<String>) {
    match expr {
        Expr::Array(items) | Expr::Yield(items) => {
            for e in items {
                collect_all_locals_in_expr(e, out);
            }
        }
        Expr::Hash(entries) => {
            for (k, v) in entries {
                collect_all_locals_in_expr(k, out);
                collect_all_locals_in_expr(v, out);
            }
        }
        Expr::Unary(_, e) => collect_all_locals_in_expr(e, out),
        Expr::Binary(_, l, r) | Expr::Index(l, r) => {
            collect_all_locals_in_expr(l, out);
            collect_all_locals_in_expr(r, out);
        }
        Expr::Range { start, end, .. } => {
            collect_all_locals_in_expr(start, out);
            collect_all_locals_in_expr(end, out);
        }
        Expr::Splat(inner) | Expr::DoubleSplat(inner) => collect_all_locals_in_expr(inner, out),
        Expr::Regex { .. } => {}
        Expr::Call {
            args,
            kw_args,
            block_arg,
            ..
        } => {
            for a in args {
                collect_all_locals_in_expr(a, out);
            }
            for (_, v) in kw_args {
                collect_all_locals_in_expr(v, out);
            }
            if let Some(ba) = block_arg {
                collect_all_locals_in_expr(ba, out);
            }
        }
        Expr::MethodCall {
            receiver,
            args,
            kw_args,
            block_arg,
            ..
        }
        | Expr::SafeCall {
            receiver,
            args,
            kw_args,
            block_arg,
            ..
        } => {
            collect_all_locals_in_expr(receiver, out);
            for a in args {
                collect_all_locals_in_expr(a, out);
            }
            for (_, v) in kw_args {
                collect_all_locals_in_expr(v, out);
            }
            if let Some(ba) = block_arg {
                collect_all_locals_in_expr(ba, out);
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
                    collect_all_locals_in_expr(a, out);
                }
            }
            for (_, v) in kw_args {
                collect_all_locals_in_expr(v, out);
            }
            if let Some(ba) = block_arg {
                collect_all_locals_in_expr(ba, out);
            }
        }
        Expr::NewObject { args, kw_args, .. } => {
            for a in args {
                collect_all_locals_in_expr(a, out);
            }
            for (_, v) in kw_args {
                collect_all_locals_in_expr(v, out);
            }
        }
        Expr::If {
            cond,
            then_body,
            else_body,
        } => {
            collect_all_locals_in_expr(cond, out);
            collect_all_locals_in_stmts(then_body, out);
            collect_all_locals_in_stmts(else_body, out);
        }
        Expr::Case {
            subject,
            whens,
            else_body,
        } => {
            collect_all_locals_in_expr(subject, out);
            for (pats, body) in whens {
                for p in pats {
                    collect_all_locals_in_expr(p, out);
                }
                collect_all_locals_in_stmts(body, out);
            }
            collect_all_locals_in_stmts(else_body, out);
        }
        Expr::Begin {
            body,
            rescue_var,
            rescue_body,
            ensure_body,
        } => {
            collect_all_locals_in_stmts(body, out);
            if let Some(rv) = rescue_var {
                out.insert(rv.clone());
            }
            collect_all_locals_in_stmts(rescue_body, out);
            collect_all_locals_in_stmts(ensure_body, out);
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
        Expr::Defined(inner) => collect_all_locals_in_expr(inner, out),
        Expr::IndexCompoundAssign {
            target, key, value, ..
        } => {
            collect_all_locals_in_expr(target, out);
            collect_all_locals_in_expr(key, out);
            collect_all_locals_in_expr(value, out);
        }
    }
}

pub(super) fn collect_all_locals_in_stmts(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Assign { name, value }
            | Stmt::CompoundAssign { name, value, .. }
            | Stmt::OrAssign { name, value }
            | Stmt::AndAssign { name, value } => {
                out.insert(name.clone());
                collect_all_locals_in_expr(value, out);
            }
            Stmt::MultiAssign { targets, values } => {
                for t in targets {
                    if let AssignTarget::Local(n) | AssignTarget::SplatLocal(n) = t {
                        out.insert(n.clone());
                    }
                }
                for v in values {
                    collect_all_locals_in_expr(v, out);
                }
            }
            Stmt::IvarAssign { value, .. }
            | Stmt::IvarCompoundAssign { value, .. }
            | Stmt::IvarOrAssign { value, .. }
            | Stmt::IvarAndAssign { value, .. }
            | Stmt::Raise(value)
            | Stmt::Return(Some(value))
            | Stmt::Expr(value) => collect_all_locals_in_expr(value, out),
            Stmt::IndexAssign { target, key, value }
            | Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                collect_all_locals_in_expr(target, out);
                collect_all_locals_in_expr(key, out);
                collect_all_locals_in_expr(value, out);
            }
            Stmt::AttrOrAssign {
                receiver, value, ..
            }
            | Stmt::AttrAndAssign {
                receiver, value, ..
            } => {
                collect_all_locals_in_expr(receiver, out);
                collect_all_locals_in_expr(value, out);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_all_locals_in_expr(cond, out);
                collect_all_locals_in_stmts(then_body, out);
                collect_all_locals_in_stmts(else_body, out);
            }
            Stmt::While { cond, body } => {
                collect_all_locals_in_expr(cond, out);
                collect_all_locals_in_stmts(body, out);
            }
            Stmt::Break | Stmt::Next | Stmt::Return(None) => {}
        }
    }
}

struct ReceiveHoister {
    next_tmp: usize,
}

impl ReceiveHoister {
    fn new() -> Self {
        Self { next_tmp: 0 }
    }

    fn fresh_tmp(&mut self) -> String {
        let name = format!("__coro_tmp_{}", self.next_tmp);
        self.next_tmp += 1;
        name
    }

    fn bind_tmp(&mut self, expr: Expr, out: &mut Vec<Stmt>) -> Expr {
        let hoisted = self.hoist_expr(&expr, out);
        if let Expr::Var(ref existing) = hoisted {
            if existing.starts_with("__coro_tmp_") {
                return hoisted;
            }
        }
        let tmp = self.fresh_tmp();
        out.push(Stmt::Assign {
            name: tmp.clone(),
            value: hoisted,
        });
        Expr::Var(tmp)
    }

    fn hoist_list_prefix(&mut self, exprs: &[Expr], out: &mut Vec<Stmt>) -> Vec<Expr> {
        let mut res = Vec::with_capacity(exprs.len());
        for (i, item) in exprs.iter().enumerate() {
            let later_has_recv = exprs[i + 1..].iter().any(expr_contains_receive);
            if later_has_recv {
                res.push(self.bind_tmp(item.clone(), out));
            } else {
                res.push(self.hoist_expr(item, out));
            }
        }
        res
    }

    fn hoist_stmts(&mut self, stmts: &[Stmt]) -> Vec<Stmt> {
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            self.hoist_stmt(stmt, &mut out);
        }
        out
    }

    fn hoist_stmts_assign_last(&mut self, stmts: &[Stmt], dst: &str) -> Vec<Stmt> {
        let mut out = Vec::new();
        if let Some((last, prefix)) = stmts.split_last() {
            for s in prefix {
                self.hoist_stmt(s, &mut out);
            }
            match last {
                Stmt::Expr(e) => {
                    let v = self.hoist_expr(e, &mut out);
                    out.push(Stmt::Assign {
                        name: dst.to_string(),
                        value: v,
                    });
                }
                other => {
                    self.hoist_stmt(other, &mut out);
                    out.push(Stmt::Assign {
                        name: dst.to_string(),
                        value: Expr::Nil,
                    });
                }
            }
        } else {
            out.push(Stmt::Assign {
                name: dst.to_string(),
                value: Expr::Nil,
            });
        }
        out
    }

    fn hoist_stmt(&mut self, stmt: &Stmt, out: &mut Vec<Stmt>) {
        if !stmt_contains_receive(stmt) {
            out.push(stmt.clone());
            return;
        }
        match stmt {
            Stmt::Assign { name, value } => {
                if is_direct_receive_call(value) {
                    let norm = match value {
                        Expr::Var(_) => Expr::Call {
                            name: "receive".to_string(),
                            args: Vec::new(),
                            kw_args: Vec::new(),
                            block: None,
                            block_arg: None,
                        },
                        other => other.clone(),
                    };
                    out.push(Stmt::Assign {
                        name: name.clone(),
                        value: norm,
                    });
                } else {
                    let v = self.hoist_expr(value, out);
                    out.push(Stmt::Assign {
                        name: name.clone(),
                        value: v,
                    });
                }
            }
            Stmt::MultiAssign { targets, values } => {
                let hvals = self.hoist_list_prefix(values, out);
                out.push(Stmt::MultiAssign {
                    targets: targets.clone(),
                    values: hvals,
                });
            }
            Stmt::CompoundAssign { name, op, value } => {
                let lhs = self.bind_tmp(Expr::Var(name.clone()), out);
                let rhs = self.hoist_expr(value, out);
                out.push(Stmt::Assign {
                    name: name.clone(),
                    value: Expr::Binary(*op, Box::new(lhs), Box::new(rhs)),
                });
            }
            Stmt::IvarAssign { name, value } => {
                let v = self.hoist_expr(value, out);
                out.push(Stmt::IvarAssign {
                    name: name.clone(),
                    value: v,
                });
            }
            Stmt::IvarCompoundAssign { name, op, value } => {
                let lhs = self.bind_tmp(Expr::Ivar(name.clone()), out);
                let rhs = self.hoist_expr(value, out);
                out.push(Stmt::IvarAssign {
                    name: name.clone(),
                    value: Expr::Binary(*op, Box::new(lhs), Box::new(rhs)),
                });
            }
            Stmt::OrAssign { name, value } | Stmt::AndAssign { name, value } => {
                let is_or = matches!(stmt, Stmt::OrAssign { .. });
                let cond = self.bind_tmp(Expr::Var(name.clone()), out);
                let mut assign_body = Vec::new();
                let rhs = self.hoist_expr(value, &mut assign_body);
                assign_body.push(Stmt::Assign {
                    name: name.clone(),
                    value: rhs,
                });
                let (then_body, else_body) = if is_or {
                    (Vec::new(), assign_body)
                } else {
                    (assign_body, Vec::new())
                };
                out.push(Stmt::If {
                    cond,
                    then_body,
                    else_body,
                });
            }
            Stmt::IvarOrAssign { name, value } | Stmt::IvarAndAssign { name, value } => {
                let is_or = matches!(stmt, Stmt::IvarOrAssign { .. });
                let cond = self.bind_tmp(Expr::Ivar(name.clone()), out);
                let mut assign_body = Vec::new();
                let rhs = self.hoist_expr(value, &mut assign_body);
                assign_body.push(Stmt::IvarAssign {
                    name: name.clone(),
                    value: rhs,
                });
                let (then_body, else_body) = if is_or {
                    (Vec::new(), assign_body)
                } else {
                    (assign_body, Vec::new())
                };
                out.push(Stmt::If {
                    cond,
                    then_body,
                    else_body,
                });
            }
            Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                let is_or = matches!(stmt, Stmt::IndexOrAssign { .. });
                let t = self.bind_tmp(target.clone(), out);
                let k = self.bind_tmp(key.clone(), out);
                let cond =
                    self.bind_tmp(Expr::Index(Box::new(t.clone()), Box::new(k.clone())), out);
                let mut assign_body = Vec::new();
                let rhs = self.hoist_expr(value, &mut assign_body);
                assign_body.push(Stmt::IndexAssign {
                    target: t,
                    key: k,
                    value: rhs,
                });
                let (then_body, else_body) = if is_or {
                    (Vec::new(), assign_body)
                } else {
                    (assign_body, Vec::new())
                };
                out.push(Stmt::If {
                    cond,
                    then_body,
                    else_body,
                });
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
                let is_or = matches!(stmt, Stmt::AttrOrAssign { .. });
                let r = self.bind_tmp(receiver.clone(), out);
                let cond = self.bind_tmp(
                    Expr::MethodCall {
                        receiver: Box::new(r.clone()),
                        method: method.clone(),
                        args: Vec::new(),
                        kw_args: Vec::new(),
                        block: None,
                        block_arg: None,
                    },
                    out,
                );
                let mut assign_body = Vec::new();
                let rhs = self.hoist_expr(value, &mut assign_body);
                assign_body.push(Stmt::Expr(Expr::MethodCall {
                    receiver: Box::new(r),
                    method: format!("{method}="),
                    args: vec![rhs],
                    kw_args: Vec::new(),
                    block: None,
                    block_arg: None,
                }));
                let (then_body, else_body) = if is_or {
                    (Vec::new(), assign_body)
                } else {
                    (assign_body, Vec::new())
                };
                out.push(Stmt::If {
                    cond,
                    then_body,
                    else_body,
                });
            }
            Stmt::IndexAssign { target, key, value } => {
                let k_recv = expr_contains_receive(key);
                let v_recv = expr_contains_receive(value);
                let t = if k_recv || v_recv {
                    self.bind_tmp(target.clone(), out)
                } else {
                    self.hoist_expr(target, out)
                };
                let k = if v_recv {
                    self.bind_tmp(key.clone(), out)
                } else {
                    self.hoist_expr(key, out)
                };
                let v = self.hoist_expr(value, out);
                out.push(Stmt::IndexAssign {
                    target: t,
                    key: k,
                    value: v,
                });
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.hoist_expr(cond, out);
                let tb = self.hoist_stmts(then_body);
                let eb = self.hoist_stmts(else_body);
                out.push(Stmt::If {
                    cond: c,
                    then_body: tb,
                    else_body: eb,
                });
            }
            Stmt::While { cond, body } => {
                if expr_contains_receive(cond) {
                    let mut loop_body = Vec::new();
                    let c = self.hoist_expr(cond, &mut loop_body);
                    loop_body.push(Stmt::If {
                        cond: Expr::Unary(UnaryOp::Not, Box::new(c)),
                        then_body: vec![Stmt::Break],
                        else_body: Vec::new(),
                    });
                    loop_body.extend(self.hoist_stmts(body));
                    out.push(Stmt::While {
                        cond: Expr::Bool(true),
                        body: loop_body,
                    });
                } else {
                    out.push(Stmt::While {
                        cond: cond.clone(),
                        body: self.hoist_stmts(body),
                    });
                }
            }
            Stmt::Raise(e) => {
                let v = self.hoist_expr(e, out);
                out.push(Stmt::Raise(v));
            }
            Stmt::Return(Some(e)) => {
                if is_direct_receive_call(e) {
                    let norm = match e {
                        Expr::Var(_) => Expr::Call {
                            name: "receive".to_string(),
                            args: Vec::new(),
                            kw_args: Vec::new(),
                            block: None,
                            block_arg: None,
                        },
                        other => other.clone(),
                    };
                    out.push(Stmt::Return(Some(norm)));
                } else {
                    let v = self.bind_tmp(e.clone(), out);
                    out.push(Stmt::Return(Some(v)));
                }
            }
            Stmt::Expr(e) => match e {
                Expr::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    let c = self.hoist_expr(cond, out);
                    let tb = self.hoist_stmts(then_body);
                    let eb = self.hoist_stmts(else_body);
                    out.push(Stmt::If {
                        cond: c,
                        then_body: tb,
                        else_body: eb,
                    });
                }
                Expr::Case {
                    subject,
                    whens,
                    else_body,
                } => {
                    let s = self.hoist_expr(subject, out);
                    let new_whens = whens
                        .iter()
                        .map(|(pats, b)| {
                            (
                                pats.iter().map(|p| self.hoist_expr(p, out)).collect(),
                                self.hoist_stmts(b),
                            )
                        })
                        .collect();
                    let new_else = self.hoist_stmts(else_body);
                    out.push(Stmt::Expr(Expr::Case {
                        subject: Box::new(s),
                        whens: new_whens,
                        else_body: new_else,
                    }));
                }
                Expr::Begin {
                    body,
                    rescue_var,
                    rescue_body,
                    ensure_body,
                } => {
                    out.push(Stmt::Expr(Expr::Begin {
                        body: self.hoist_stmts(body),
                        rescue_var: rescue_var.clone(),
                        rescue_body: self.hoist_stmts(rescue_body),
                        ensure_body: self.hoist_stmts(ensure_body),
                    }));
                }
                other if is_direct_receive_call(other) => {
                    let norm = match other {
                        Expr::Var(_) => Expr::Call {
                            name: "receive".to_string(),
                            args: Vec::new(),
                            kw_args: Vec::new(),
                            block: None,
                            block_arg: None,
                        },
                        val => val.clone(),
                    };
                    out.push(Stmt::Expr(norm));
                }
                other => {
                    let v = self.hoist_expr(other, out);
                    out.push(Stmt::Expr(v));
                }
            },
            Stmt::Break | Stmt::Next | Stmt::Return(None) => out.push(stmt.clone()),
        }
    }

    fn hoist_expr(&mut self, expr: &Expr, out: &mut Vec<Stmt>) -> Expr {
        if !expr_contains_receive(expr) {
            return expr.clone();
        }
        match expr {
            Expr::Var(name) if name == "receive" => {
                let tmp = self.fresh_tmp();
                out.push(Stmt::Assign {
                    name: tmp.clone(),
                    value: Expr::Call {
                        name: "receive".to_string(),
                        args: Vec::new(),
                        kw_args: Vec::new(),
                        block: None,
                        block_arg: None,
                    },
                });
                Expr::Var(tmp)
            }
            Expr::Call {
                name,
                args,
                kw_args,
                block: None,
                block_arg: None,
            } if name == "receive" && kw_args.is_empty() => {
                let hargs = self.hoist_list_prefix(args, out);
                let tmp = self.fresh_tmp();
                out.push(Stmt::Assign {
                    name: tmp.clone(),
                    value: Expr::Call {
                        name: "receive".to_string(),
                        args: hargs,
                        kw_args: Vec::new(),
                        block: None,
                        block_arg: None,
                    },
                });
                Expr::Var(tmp)
            }
            Expr::Unary(op, inner) => {
                let hi = self.hoist_expr(inner, out);
                Expr::Unary(*op, Box::new(hi))
            }
            Expr::Binary(op @ (BinOp::And | BinOp::Or), lhs, rhs) => {
                if expr_contains_receive(rhs) {
                    let lv = self.bind_tmp((**lhs).clone(), out);
                    let tmp = self.fresh_tmp();
                    let mut rhs_stmts = Vec::new();
                    let rv = self.hoist_expr(rhs, &mut rhs_stmts);
                    rhs_stmts.push(Stmt::Assign {
                        name: tmp.clone(),
                        value: rv,
                    });
                    let short_stmts = vec![Stmt::Assign {
                        name: tmp.clone(),
                        value: lv.clone(),
                    }];
                    let (tb, eb) = if matches!(op, BinOp::And) {
                        (rhs_stmts, short_stmts)
                    } else {
                        (short_stmts, rhs_stmts)
                    };
                    out.push(Stmt::If {
                        cond: lv,
                        then_body: tb,
                        else_body: eb,
                    });
                    Expr::Var(tmp)
                } else {
                    let hl = self.hoist_expr(lhs, out);
                    Expr::Binary(*op, Box::new(hl), rhs.clone())
                }
            }
            Expr::Binary(op, lhs, rhs) => {
                let hl = if expr_contains_receive(rhs) {
                    self.bind_tmp((**lhs).clone(), out)
                } else {
                    self.hoist_expr(lhs, out)
                };
                let hr = self.hoist_expr(rhs, out);
                Expr::Binary(*op, Box::new(hl), Box::new(hr))
            }
            Expr::Index(target, key) => {
                let ht = if expr_contains_receive(key) {
                    self.bind_tmp((**target).clone(), out)
                } else {
                    self.hoist_expr(target, out)
                };
                let hk = self.hoist_expr(key, out);
                Expr::Index(Box::new(ht), Box::new(hk))
            }
            Expr::IndexCompoundAssign {
                target,
                key,
                op,
                value,
            } => {
                let ht = self.hoist_expr(target, out);
                let hk = self.hoist_expr(key, out);
                let hv = self.hoist_expr(value, out);
                Expr::IndexCompoundAssign {
                    target: Box::new(ht),
                    key: Box::new(hk),
                    op: *op,
                    value: Box::new(hv),
                }
            }
            Expr::Range {
                start,
                end,
                exclusive,
            } => {
                let hs = if expr_contains_receive(end) {
                    self.bind_tmp((**start).clone(), out)
                } else {
                    self.hoist_expr(start, out)
                };
                let he = self.hoist_expr(end, out);
                Expr::Range {
                    start: Box::new(hs),
                    end: Box::new(he),
                    exclusive: *exclusive,
                }
            }
            Expr::Splat(inner) => Expr::Splat(Box::new(self.hoist_expr(inner, out))),
            Expr::DoubleSplat(inner) => Expr::DoubleSplat(Box::new(self.hoist_expr(inner, out))),
            Expr::Regex { .. } => expr.clone(),
            Expr::Array(items) => Expr::Array(self.hoist_list_prefix(items, out)),
            Expr::Yield(items) => Expr::Yield(self.hoist_list_prefix(items, out)),
            Expr::Hash(entries) => {
                let mut flat = Vec::with_capacity(entries.len() * 2);
                for (k, v) in entries {
                    flat.push(k.clone());
                    flat.push(v.clone());
                }
                let hflat = self.hoist_list_prefix(&flat, out);
                let mut out_entries = Vec::with_capacity(entries.len());
                for chunk in hflat.chunks_exact(2) {
                    out_entries.push((chunk[0].clone(), chunk[1].clone()));
                }
                Expr::Hash(out_entries)
            }
            Expr::NewObject {
                class_name,
                args,
                kw_args,
            } => {
                let mut seq = Vec::with_capacity(args.len() + kw_args.len());
                seq.extend_from_slice(args);
                for (_, v) in kw_args {
                    seq.push(v.clone());
                }
                let mut hseq = self.hoist_list_prefix(&seq, out);
                let hkw_vals = hseq.split_off(args.len());
                let hkw = kw_args
                    .iter()
                    .map(|(k, _)| k.clone())
                    .zip(hkw_vals)
                    .collect();
                Expr::NewObject {
                    class_name: class_name.clone(),
                    args: hseq,
                    kw_args: hkw,
                }
            }
            Expr::Call {
                name,
                args,
                kw_args,
                block,
                block_arg,
            } => {
                let mut seq = Vec::with_capacity(args.len() + kw_args.len() + 1);
                seq.extend_from_slice(args);
                for (_, v) in kw_args {
                    seq.push(v.clone());
                }
                if let Some(ba) = block_arg {
                    seq.push((**ba).clone());
                }
                let mut hseq = self.hoist_list_prefix(&seq, out);
                let hba = block_arg.as_ref().map(|_| Box::new(hseq.pop().unwrap()));
                let hkw_vals = hseq.split_off(args.len());
                let hkw = kw_args
                    .iter()
                    .map(|(k, _)| k.clone())
                    .zip(hkw_vals)
                    .collect();
                Expr::Call {
                    name: name.clone(),
                    args: hseq,
                    kw_args: hkw,
                    block: block.clone(),
                    block_arg: hba,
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
                let mut seq = Vec::with_capacity(args.len() + kw_args.len() + 2);
                seq.push((**receiver).clone());
                seq.extend_from_slice(args);
                for (_, v) in kw_args {
                    seq.push(v.clone());
                }
                if let Some(ba) = block_arg {
                    seq.push((**ba).clone());
                }
                let mut hseq = self.hoist_list_prefix(&seq, out);
                let hba = block_arg.as_ref().map(|_| Box::new(hseq.pop().unwrap()));
                let hrecv = Box::new(hseq.remove(0));
                let hkw_vals = hseq.split_off(args.len());
                let hkw = kw_args
                    .iter()
                    .map(|(k, _)| k.clone())
                    .zip(hkw_vals)
                    .collect();
                Expr::MethodCall {
                    receiver: hrecv,
                    method: method.clone(),
                    args: hseq,
                    kw_args: hkw,
                    block: block.clone(),
                    block_arg: hba,
                }
            }
            Expr::SafeCall {
                receiver,
                method,
                args,
                kw_args,
                block,
                block_arg,
            } => {
                let mut seq = Vec::with_capacity(args.len() + kw_args.len() + 2);
                seq.push((**receiver).clone());
                seq.extend_from_slice(args);
                for (_, v) in kw_args {
                    seq.push(v.clone());
                }
                if let Some(ba) = block_arg {
                    seq.push((**ba).clone());
                }
                let mut hseq = self.hoist_list_prefix(&seq, out);
                let hba = block_arg.as_ref().map(|_| Box::new(hseq.pop().unwrap()));
                let hrecv = Box::new(hseq.remove(0));
                let hkw_vals = hseq.split_off(args.len());
                let hkw = kw_args
                    .iter()
                    .map(|(k, _)| k.clone())
                    .zip(hkw_vals)
                    .collect();
                Expr::SafeCall {
                    receiver: hrecv,
                    method: method.clone(),
                    args: hseq,
                    kw_args: hkw,
                    block: block.clone(),
                    block_arg: hba,
                }
            }
            Expr::Super {
                explicit_args,
                kw_args,
                block,
                block_arg,
            } => {
                let arg_count = explicit_args.as_ref().map_or(0, |a| a.len());
                let mut seq = Vec::with_capacity(arg_count + kw_args.len() + 1);
                if let Some(args) = explicit_args {
                    seq.extend_from_slice(args);
                }
                for (_, v) in kw_args {
                    seq.push(v.clone());
                }
                if let Some(ba) = block_arg {
                    seq.push((**ba).clone());
                }
                let mut hseq = self.hoist_list_prefix(&seq, out);
                let hba = block_arg.as_ref().map(|_| Box::new(hseq.pop().unwrap()));
                let hkw_vals = hseq.split_off(arg_count);
                let hkw = kw_args
                    .iter()
                    .map(|(k, _)| k.clone())
                    .zip(hkw_vals)
                    .collect();
                Expr::Super {
                    explicit_args: explicit_args.as_ref().map(|_| hseq),
                    kw_args: hkw,
                    block: block.clone(),
                    block_arg: hba,
                }
            }
            Expr::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.hoist_expr(cond, out);
                let tmp = self.fresh_tmp();
                let tb = self.hoist_stmts_assign_last(then_body, &tmp);
                let eb = self.hoist_stmts_assign_last(else_body, &tmp);
                out.push(Stmt::If {
                    cond: c,
                    then_body: tb,
                    else_body: eb,
                });
                Expr::Var(tmp)
            }
            Expr::Case {
                subject,
                whens,
                else_body,
            } => {
                let s = self.hoist_expr(subject, out);
                let tmp = self.fresh_tmp();
                let new_whens = whens
                    .iter()
                    .map(|(pats, b)| {
                        (
                            pats.iter().map(|p| self.hoist_expr(p, out)).collect(),
                            self.hoist_stmts_assign_last(b, &tmp),
                        )
                    })
                    .collect();
                let new_else = self.hoist_stmts_assign_last(else_body, &tmp);
                out.push(Stmt::Expr(Expr::Case {
                    subject: Box::new(s),
                    whens: new_whens,
                    else_body: new_else,
                }));
                Expr::Var(tmp)
            }
            Expr::Begin {
                body,
                rescue_var,
                rescue_body,
                ensure_body,
            } => {
                let tmp = self.fresh_tmp();
                out.push(Stmt::Expr(Expr::Begin {
                    body: self.hoist_stmts_assign_last(body, &tmp),
                    rescue_var: rescue_var.clone(),
                    rescue_body: self.hoist_stmts_assign_last(rescue_body, &tmp),
                    ensure_body: self.hoist_stmts(ensure_body),
                }));
                Expr::Var(tmp)
            }
            other => other.clone(),
        }
    }
}

pub(super) fn hoist_program_receives(prog: &mut Program) {
    for c in &mut prog.classes {
        for m in &mut c.methods {
            if stmts_contain_receive(&m.body) {
                let mut h = ReceiveHoister::new();
                m.body = h.hoist_stmts(&m.body);
            }
        }
    }
    for md in &mut prog.modules {
        for m in &mut md.methods {
            if m.name.starts_with("self.") && stmts_contain_receive(&m.body) {
                let mut h = ReceiveHoister::new();
                m.body = h.hoist_stmts(&m.body);
            }
        }
    }
    for f in &mut prog.functions {
        if stmts_contain_receive(&f.body) {
            let mut h = ReceiveHoister::new();
            f.body = h.hoist_stmts(&f.body);
        }
    }
    if stmts_contain_receive(&prog.top_level) {
        let mut h = ReceiveHoister::new();
        prog.top_level = h.hoist_stmts(&prog.top_level);
    }
}
