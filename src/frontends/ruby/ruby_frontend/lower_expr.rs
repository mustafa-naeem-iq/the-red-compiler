use crate::actor::{
    ACTOR_HELPER_ARR_EXTEND, ACTOR_HELPER_ARR_JOIN, ACTOR_HELPER_ARR_NEW, ACTOR_HELPER_ARR_PUSH,
    ACTOR_HELPER_BIT_SHL, ACTOR_HELPER_BIT_SHR, ACTOR_HELPER_BLOCK_CURRENT,
    ACTOR_HELPER_CLOSURE_CALL, ACTOR_HELPER_CORO_SUSPEND, ACTOR_HELPER_CRASH,
    ACTOR_HELPER_DYNAMIC_RESPOND_TO, ACTOR_HELPER_DYNAMIC_SEND, ACTOR_HELPER_EMPTY,
    ACTOR_HELPER_FLOAT_FROM_BITS, ACTOR_HELPER_HAS_KEY, ACTOR_HELPER_HTTP_PARSE_REQUEST,
    ACTOR_HELPER_HTTP_PARSE_STREAM, ACTOR_HELPER_INCLUDE, ACTOR_HELPER_INDEX_GET,
    ACTOR_HELPER_INDEX_SET, ACTOR_HELPER_INT_MOD, ACTOR_HELPER_IS_A, ACTOR_HELPER_LEN,
    ACTOR_HELPER_LINK, ACTOR_HELPER_MAP_CLEAR, ACTOR_HELPER_MAP_DELETE,
    ACTOR_HELPER_MAP_ENTRY_KEY, ACTOR_HELPER_MAP_ENTRY_VAL, ACTOR_HELPER_MAP_KEYS,
    ACTOR_HELPER_MAP_MERGE, ACTOR_HELPER_MAP_NEW, ACTOR_HELPER_MAP_NEW_DEFAULT,
    ACTOR_HELPER_MAP_SET, ACTOR_HELPER_MAP_VALUES, ACTOR_HELPER_MONITOR,
    ACTOR_HELPER_NIF_CALL_ASYNC, ACTOR_HELPER_NIF_CALL_SYNC, ACTOR_HELPER_NODES,
    ACTOR_HELPER_NODE_CONNECT, ACTOR_HELPER_NODE_SELF, ACTOR_HELPER_OBJ_GET_FIELD,
    ACTOR_HELPER_OBJ_GET_SLOT, ACTOR_HELPER_OBJ_IVAR_DEFINED, ACTOR_HELPER_OBJ_NEW,
    ACTOR_HELPER_OBJ_NEW_SIZED, ACTOR_HELPER_PORT_CALL, ACTOR_HELPER_PORT_CALL_ASYNC,
    ACTOR_HELPER_PUSH, ACTOR_HELPER_PUSH_ARG, ACTOR_HELPER_PUSH_ARGS_ARRAY, ACTOR_HELPER_PUTS,
    ACTOR_HELPER_RAISE, ACTOR_HELPER_RANGE_BOUNDS, ACTOR_HELPER_RANGE_NEW,
    ACTOR_HELPER_RANGE_NEW_EXCL, ACTOR_HELPER_RANGE_TO_A, ACTOR_HELPER_RECV_TRY,
    ACTOR_HELPER_REGEX_GSUB, ACTOR_HELPER_REGEX_MATCH, ACTOR_HELPER_REGEX_MATCH_BOOL,
    ACTOR_HELPER_REGEX_MATCH_INDEX, ACTOR_HELPER_REGEX_NEW, ACTOR_HELPER_REGEX_QUOTE,
    ACTOR_HELPER_REGEX_SCAN, ACTOR_HELPER_REGEX_SOURCE, ACTOR_HELPER_REGEX_SUB,
    ACTOR_HELPER_REGISTER, ACTOR_HELPER_RESCUE_ENTER, ACTOR_HELPER_RUBY_ADD,
    ACTOR_HELPER_RUBY_CLASS, ACTOR_HELPER_RUBY_DIV, ACTOR_HELPER_RUBY_LT, ACTOR_HELPER_RUBY_MUL,
    ACTOR_HELPER_RUBY_SUB, ACTOR_HELPER_SELF_PID, ACTOR_HELPER_SEND, ACTOR_HELPER_SEND_AFTER,
    ACTOR_HELPER_SPAWN, ACTOR_HELPER_SPAWN_SUPERVISED, ACTOR_HELPER_STR_ENDS_WITH,
    ACTOR_HELPER_STR_FREEZE, ACTOR_HELPER_STR_LJUST, ACTOR_HELPER_STR_SPLIT,
    ACTOR_HELPER_STR_STARTS_WITH, ACTOR_HELPER_STR_STRIP, ACTOR_HELPER_TCP_CLOSE,
    ACTOR_HELPER_TCP_CONNECT, ACTOR_HELPER_TCP_LISTEN, ACTOR_HELPER_TCP_LOCAL_PORT,
    ACTOR_HELPER_TCP_WRITE, ACTOR_HELPER_TLS_LISTEN, ACTOR_HELPER_TO_F, ACTOR_HELPER_TO_I,
    ACTOR_HELPER_TO_STR, ACTOR_HELPER_TRAP_EXIT, ACTOR_HELPER_TYPE_OF, ACTOR_HELPER_VAL_EQ,
    ACTOR_HELPER_WHEREIS, ACTOR_HELPER_WHEREIS_REMOTE,
};
use crate::ir::{LabelId, SelectCond, VReg};
use crate::value::{RED_TYPE_OBJECT, RED_TYPE_RANGE, RED_UNDEF, RedValue, intern_symbol};

use super::analysis::{FnSig, expr_is_known_int_static, should_inline_iter_block};
use super::ast::{BinOp, Block, Expr, UnaryOp};
use super::lexer::RubyFrontendError;
use super::lower::{FnLowerer, LoopFrame};

impl<'a> FnLowerer<'a> {
    pub(super) fn current_ivar_slot(&self, name: &str) -> Option<usize> {
        let cls = self.current_class.as_deref()?;
        self.layout
            .class_shapes
            .get(cls)
            .and_then(|s| s.field_slots.get(name).copied())
    }

    fn expr_is_known_int(&self, expr: &Expr) -> bool {
        expr_is_known_int_static(expr, &self.known_ints)
    }

    fn expr_is_known_imm_non_float(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Int(_) | Expr::Bool(_) | Expr::Nil | Expr::Sym(_) | Expr::Const(_) => true,
            Expr::Var(name) => self.known_ints.contains(name),
            Expr::Unary(UnaryOp::Neg, inner) => self.expr_is_known_int(inner),
            Expr::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod, l, r) => {
                self.expr_is_known_int(l) && self.expr_is_known_int(r)
            }
            _ => false,
        }
    }

    fn expr_is_float_or_str(expr: &Expr) -> bool {
        matches!(expr, Expr::Float(_) | Expr::Str(_))
    }

    pub(super) fn lower_cond_branch(
        &mut self,
        cond: &Expr,
        l_true: LabelId,
        l_false: LabelId,
    ) -> Result<(), RubyFrontendError> {
        match cond {
            Expr::Unary(UnaryOp::Not, inner) => self.lower_cond_branch(inner, l_false, l_true),
            Expr::Binary(BinOp::And, lhs, rhs) => {
                let l_rhs = self.b.new_label();
                self.lower_cond_branch(lhs, l_rhs, l_false)?;
                self.b.bind_label(l_rhs);
                self.lower_cond_branch(rhs, l_true, l_false)
            }
            Expr::Binary(BinOp::Or, lhs, rhs) => {
                let l_rhs = self.b.new_label();
                self.lower_cond_branch(lhs, l_true, l_rhs)?;
                self.b.bind_label(l_rhs);
                self.lower_cond_branch(rhs, l_true, l_false)
            }
            Expr::Binary(op @ (BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), lhs, rhs) => {
                let lv = self.lower_expr(lhs)?;
                let rv = self.lower_expr(rhs)?;
                let (x, y, true_on_lt) = match op {
                    BinOp::Lt => (lv, rv, true),
                    BinOp::Gt => (rv, lv, true),
                    BinOp::Le => (rv, lv, false),
                    BinOp::Ge => (lv, rv, false),
                    _ => unreachable!(),
                };
                if self.expr_is_known_int(lhs) && self.expr_is_known_int(rhs) {
                    if true_on_lt {
                        self.b.branch_lt(x, y, l_true, l_false);
                    } else {
                        self.b.branch_lt(x, y, l_false, l_true);
                    }
                    return Ok(());
                }
                if matches!(lhs.as_ref(), Expr::Float(_)) || matches!(rhs.as_ref(), Expr::Float(_))
                {
                    let raw_lt = self.b.call_helper(ACTOR_HELPER_RUBY_LT, x, y);
                    if true_on_lt {
                        self.b.branch_eq(raw_lt, self.v_true, l_true, l_false);
                    } else {
                        self.b.branch_eq(raw_lt, self.v_true, l_false, l_true);
                    }
                    return Ok(());
                }
                let and_bits = self.b.bit_and(x, y);
                let tag_bits = self.b.bit_and(and_bits, self.one_raw);
                let l_int = self.b.new_label();
                let l_slow = self.b.new_label();
                self.b.branch_eq(tag_bits, self.one_raw, l_int, l_slow);

                self.b.bind_label(l_int);
                if true_on_lt {
                    self.b.branch_lt(x, y, l_true, l_false);
                } else {
                    self.b.branch_lt(x, y, l_false, l_true);
                }

                self.b.bind_label(l_slow);
                let raw_lt = self.b.call_helper(ACTOR_HELPER_RUBY_LT, x, y);
                if true_on_lt {
                    self.b.branch_eq(raw_lt, self.v_true, l_true, l_false);
                } else {
                    self.b.branch_eq(raw_lt, self.v_true, l_false, l_true);
                }
                Ok(())
            }
            Expr::Binary(op @ (BinOp::Eq | BinOp::Ne), lhs, rhs) => {
                let lv = self.lower_expr(lhs)?;
                let rv = self.lower_expr(rhs)?;
                let (eq_t, eq_f) = if matches!(op, BinOp::Eq) {
                    (l_true, l_false)
                } else {
                    (l_false, l_true)
                };
                if self.expr_is_known_imm_non_float(lhs) && self.expr_is_known_imm_non_float(rhs) {
                    self.b.branch_eq(lv, rv, eq_t, eq_f);
                    return Ok(());
                }
                let and_bits = self.b.bit_and(lv, rv);
                let tag_bits = self.b.bit_and(and_bits, self.one_raw);
                let l_int = self.b.new_label();
                let l_slow = self.b.new_label();
                self.b.branch_eq(tag_bits, self.one_raw, l_int, l_slow);

                self.b.bind_label(l_int);
                self.b.branch_eq(lv, rv, eq_t, eq_f);

                self.b.bind_label(l_slow);
                let eq = self.b.call_helper(ACTOR_HELPER_VAL_EQ, lv, rv);
                self.b.branch_eq(eq, self.v_true, eq_t, eq_f);
                Ok(())
            }
            _ => {
                let cv = self.lower_expr(cond)?;
                self.branch_on_ruby_truthy(cv, l_true, l_false);
                Ok(())
            }
        }
    }

    fn lower_int_or_ruby_helper(
        &mut self,
        lhs: VReg,
        rhs: VReg,
        expr_hint: Option<(&Expr, &Expr)>,
        helper_idx: u16,
        fast_op: impl FnOnce(&mut Self, VReg, VReg) -> VReg,
    ) -> VReg {
        if let Some((le, re)) = expr_hint {
            if self.expr_is_known_int(le) && self.expr_is_known_int(re) {
                return fast_op(self, lhs, rhs);
            }
            if Self::expr_is_float_or_str(le) || Self::expr_is_float_or_str(re) {
                return self.b.call_helper(helper_idx, lhs, rhs);
            }
        }
        let and_bits = self.b.bit_and(lhs, rhs);
        let tag_bits = self.b.bit_and(and_bits, self.one_raw);
        let l_int = self.b.new_label();
        let l_slow = self.b.new_label();
        let l_done = self.b.new_label();
        let out = self.b.new_vreg();
        self.b.branch_eq(tag_bits, self.one_raw, l_int, l_slow);

        self.b.bind_label(l_int);
        let fast_v = fast_op(self, lhs, rhs);
        self.b.mov(out, fast_v);
        self.b.jump(l_done);

        self.b.bind_label(l_slow);
        let slow_v = self.b.call_helper(helper_idx, lhs, rhs);
        self.b.mov(out, slow_v);
        self.b.jump(l_done);

        self.b.bind_label(l_done);
        out
    }

    fn lower_div_mod(
        &mut self,
        is_mod: bool,
        lhs: VReg,
        rhs: VReg,
        expr_hint: Option<(&Expr, &Expr)>,
    ) -> VReg {
        let helper_idx = if is_mod {
            ACTOR_HELPER_INT_MOD
        } else {
            ACTOR_HELPER_RUBY_DIV
        };
        if let Some((le, re)) = expr_hint {
            if Self::expr_is_float_or_str(le) || Self::expr_is_float_or_str(re) {
                return self.b.call_helper(helper_idx, lhs, rhs);
            }
        }
        let both_ints = expr_hint
            .is_some_and(|(le, re)| self.expr_is_known_int(le) && self.expr_is_known_int(re));
        let l_nz_check = self.b.new_label();
        let l_fast = self.b.new_label();
        let l_slow = self.b.new_label();
        let l_done = self.b.new_label();
        let out = self.b.new_vreg();

        if both_ints {
            self.b.branch_eq(rhs, self.one_raw, l_slow, l_fast);
        } else {
            let and_bits = self.b.bit_and(lhs, rhs);
            let tag_bits = self.b.bit_and(and_bits, self.one_raw);
            self.b.branch_eq(tag_bits, self.one_raw, l_nz_check, l_slow);

            self.b.bind_label(l_nz_check);
            self.b.branch_eq(rhs, self.one_raw, l_slow, l_fast);
        }

        self.b.bind_label(l_fast);
        let a = self.b.sar_imm(lhs, 1);
        let b = self.b.sar_imm(rhs, 1);
        let raw_q = if is_mod {
            self.b.rem(a, b)
        } else {
            self.b.div(a, b)
        };
        let shifted = self.b.shl_imm(raw_q, 1);
        let tagged = self.b.bit_or(shifted, self.one_raw);
        self.b.mov(out, tagged);
        self.b.jump(l_done);

        self.b.bind_label(l_slow);
        let slow_v = self.b.call_helper(helper_idx, lhs, rhs);
        self.b.mov(out, slow_v);
        self.b.jump(l_done);

        self.b.bind_label(l_done);
        out
    }

    fn lower_eq(
        &mut self,
        lhs: VReg,
        rhs: VReg,
        expr_hint: Option<(&Expr, &Expr)>,
        invert: bool,
    ) -> VReg {
        let (on_eq, on_ne) = if invert {
            (self.v_false, self.v_true)
        } else {
            (self.v_true, self.v_false)
        };
        if let Some((le, re)) = expr_hint {
            if self.expr_is_known_imm_non_float(le) && self.expr_is_known_imm_non_float(re) {
                return self.b.select(SelectCond::Eq, lhs, rhs, on_eq, on_ne);
            }
        }
        let l_check_non_heap = self.b.new_label();
        let l_check_both_int = self.b.new_label();
        let l_ret_eq = self.b.new_label();
        let l_ret_ne = self.b.new_label();
        let l_slow = self.b.new_label();
        let l_done = self.b.new_label();
        let out = self.b.new_vreg();

        self.b
            .branch_eq(lhs, rhs, l_check_non_heap, l_check_both_int);

        self.b.bind_label(l_check_non_heap);
        let mask7 = self.b.const_i64(0x7);
        let tag7 = self.b.bit_and(lhs, mask7);
        self.b.branch_eq(tag7, self.two_raw, l_slow, l_ret_eq);

        self.b.bind_label(l_check_both_int);
        let and_bits = self.b.bit_and(lhs, rhs);
        let tag1 = self.b.bit_and(and_bits, self.one_raw);
        self.b.branch_eq(tag1, self.one_raw, l_ret_ne, l_slow);

        self.b.bind_label(l_ret_eq);
        self.b.mov(out, on_eq);
        self.b.jump(l_done);

        self.b.bind_label(l_ret_ne);
        self.b.mov(out, on_ne);
        self.b.jump(l_done);

        self.b.bind_label(l_slow);
        let slow_eq = self.b.call_helper(ACTOR_HELPER_VAL_EQ, lhs, rhs);
        if invert {
            let flipped = self.b.select(
                SelectCond::Eq,
                slow_eq,
                self.v_true,
                self.v_false,
                self.v_true,
            );
            self.b.mov(out, flipped);
        } else {
            self.b.mov(out, slow_eq);
        }
        self.b.jump(l_done);

        self.b.bind_label(l_done);
        out
    }

    fn lower_cmp(
        &mut self,
        lhs: VReg,
        rhs: VReg,
        expr_hint: Option<(&Expr, &Expr)>,
        swap: bool,
        invert: bool,
    ) -> VReg {
        let (x, y) = if swap { (rhs, lhs) } else { (lhs, rhs) };
        let (on_t, on_f) = if invert {
            (self.v_false, self.v_true)
        } else {
            (self.v_true, self.v_false)
        };
        if let Some((le, re)) = expr_hint {
            if self.expr_is_known_int(le) && self.expr_is_known_int(re) {
                return self.b.select(SelectCond::Lt, x, y, on_t, on_f);
            }
        }
        let and_bits = self.b.bit_and(x, y);
        let tag_bits = self.b.bit_and(and_bits, self.one_raw);
        let l_int = self.b.new_label();
        let l_slow = self.b.new_label();
        let l_done = self.b.new_label();
        let out = self.b.new_vreg();
        self.b.branch_eq(tag_bits, self.one_raw, l_int, l_slow);

        self.b.bind_label(l_int);
        let fast_v = self.b.select(SelectCond::Lt, x, y, on_t, on_f);
        self.b.mov(out, fast_v);
        self.b.jump(l_done);

        self.b.bind_label(l_slow);
        let raw_lt = self.b.call_helper(ACTOR_HELPER_RUBY_LT, x, y);
        if invert {
            let flipped = self.b.select(
                SelectCond::Eq,
                raw_lt,
                self.v_true,
                self.v_false,
                self.v_true,
            );
            self.b.mov(out, flipped);
        } else {
            self.b.mov(out, raw_lt);
        }
        self.b.jump(l_done);

        self.b.bind_label(l_done);
        out
    }

    pub(super) fn lower_binop(
        &mut self,
        op: BinOp,
        lhs: VReg,
        rhs: VReg,
        expr_hint: Option<(&Expr, &Expr)>,
    ) -> Result<VReg, RubyFrontendError> {
        match op {
            BinOp::Add => Ok(self.lower_int_or_ruby_helper(
                lhs,
                rhs,
                expr_hint,
                ACTOR_HELPER_RUBY_ADD,
                |this, l, r| {
                    let adj = this.b.sub(l, this.one_raw);
                    this.b.add(adj, r)
                },
            )),
            BinOp::Sub => Ok(self.lower_int_or_ruby_helper(
                lhs,
                rhs,
                expr_hint,
                ACTOR_HELPER_RUBY_SUB,
                |this, l, r| {
                    let diff = this.b.sub(l, r);
                    this.b.add(diff, this.one_raw)
                },
            )),
            BinOp::Mul => Ok(self.lower_int_or_ruby_helper(
                lhs,
                rhs,
                expr_hint,
                ACTOR_HELPER_RUBY_MUL,
                |this, l, r| {
                    let a = this.b.sar_imm(l, 1);
                    let b = this.b.sar_imm(r, 1);
                    let p = this.b.mul(a, b);
                    let shifted = this.b.shl_imm(p, 1);
                    this.b.bit_or(shifted, this.one_raw)
                },
            )),
            BinOp::Div => Ok(self.lower_div_mod(false, lhs, rhs, expr_hint)),
            BinOp::Mod => Ok(self.lower_div_mod(true, lhs, rhs, expr_hint)),
            BinOp::Eq => Ok(self.lower_eq(lhs, rhs, expr_hint, false)),
            BinOp::Ne => Ok(self.lower_eq(lhs, rhs, expr_hint, true)),
            BinOp::Lt => Ok(self.lower_cmp(lhs, rhs, expr_hint, false, false)),
            BinOp::Le => Ok(self.lower_cmp(lhs, rhs, expr_hint, true, true)),
            BinOp::Gt => Ok(self.lower_cmp(lhs, rhs, expr_hint, true, false)),
            BinOp::Ge => Ok(self.lower_cmp(lhs, rhs, expr_hint, false, true)),
            BinOp::BitAnd => Ok(self.b.bit_and(lhs, rhs)),
            BinOp::BitOr => Ok(self.b.bit_or(lhs, rhs)),
            BinOp::BitXor => {
                let or_v = self.b.bit_or(lhs, rhs);
                let and_v = self.b.bit_and(lhs, rhs);
                let diff = self.b.sub(or_v, and_v);
                Ok(self.b.bit_or(diff, self.one_raw))
            }
            BinOp::Shl => Ok(self.b.call_helper(ACTOR_HELPER_BIT_SHL, lhs, rhs)),
            BinOp::Shr => Ok(self.b.call_helper(ACTOR_HELPER_BIT_SHR, lhs, rhs)),
            BinOp::Match => Ok(self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_INDEX, lhs, rhs)),
            BinOp::NotMatch => {
                let m = self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_BOOL, lhs, rhs);
                Ok(self
                    .b
                    .select(SelectCond::Eq, m, self.v_true, self.v_false, self.v_true))
            }
            BinOp::And | BinOp::Or => unreachable!("short-circuited in lower_expr"),
        }
    }

    pub(super) fn lower_expr(&mut self, expr: &Expr) -> Result<VReg, RubyFrontendError> {
        match expr {
            Expr::Int(n) => Ok(self.b.const_i64(RedValue::from_int(*n).0)),
            Expr::Float(f) => {
                if let Some(rv) = RedValue::from_flonum(*f) {
                    Ok(self.b.const_i64(rv.0))
                } else {
                    let bits = self.b.const_i64(f.to_bits() as i64);
                    Ok(self
                        .b
                        .call_helper(ACTOR_HELPER_FLOAT_FROM_BITS, bits, self.zero))
                }
            }
            Expr::Bool(true) => Ok(self.v_true),
            Expr::Bool(false) => Ok(self.v_false),
            Expr::Nil => Ok(self.nil),
            Expr::Sym(s) => Ok(self.emit_sym_imm(s)),
            Expr::Const(s) => {
                if self.const_eval_depth < 16 {
                    if let Some(ce) = self.resolve_const_expr(s).cloned() {
                        self.const_eval_depth += 1;
                        let r = self.lower_expr(&ce);
                        self.const_eval_depth -= 1;
                        return r;
                    }
                }
                Ok(self.emit_sym_imm(s))
            }
            Expr::Str(s) => Ok(self.emit_sym_str(s)),
            Expr::SelfRef => self
                .locals
                .get("self")
                .copied()
                .ok_or_else(|| RubyFrontendError::new("'self' used outside class method")),
            Expr::Var(name) => {
                if self.locals.contains_key(name) {
                    self.read_local_var(name)
                } else if matches!(
                    name.as_str(),
                    "self_pid" | "sender_pid" | "receive" | "node_self" | "nodes"
                ) {
                    self.lower_builtin_call(name, &[])
                } else if self.current_class.as_ref().is_some_and(|c| {
                    if self.in_class_method {
                        name == "new"
                            || self
                                .layout
                                .class_sigs
                                .contains_key(&(c.clone(), format!("self.{name}")))
                    } else {
                        self.layout
                            .class_sigs
                            .contains_key(&(c.clone(), name.clone()))
                    }
                }) {
                    self.lower_call(name, &[], &[], None, None)
                } else if self.layout.fn_sigs.contains_key(name) {
                    self.lower_call(name, &[], &[], None, None)
                } else {
                    Err(RubyFrontendError::new(format!(
                        "undefined local variable or method '{name}'"
                    )))
                }
            }
            Expr::Ivar(name) => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                if let Some(slot_idx) = self.current_ivar_slot(name) {
                    let slot_v = self.b.const_i64(RedValue::from_int(slot_idx as i64).0);
                    Ok(self
                        .b
                        .call_helper(ACTOR_HELPER_OBJ_GET_SLOT, self_v, slot_v))
                } else {
                    let fld = self.emit_sym_imm(name);
                    Ok(self.b.call_helper(ACTOR_HELPER_OBJ_GET_FIELD, self_v, fld))
                }
            }
            Expr::Array(items) => {
                let arr = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                for item in items {
                    if let Expr::Splat(inner) = item {
                        let iv = self.lower_expr(inner)?;
                        let _ = self.b.call_helper(ACTOR_HELPER_ARR_EXTEND, arr, iv);
                    } else {
                        let iv = self.lower_expr(item)?;
                        let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, iv);
                    }
                }
                Ok(arr)
            }
            Expr::Hash(entries) => {
                let map = self
                    .b
                    .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
                for (k, v) in entries {
                    if let Expr::DoubleSplat(inner) = k {
                        let hv = self.lower_expr(inner)?;
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, map, hv);
                    } else {
                        let kv = self.lower_expr(k)?;
                        let vv = self.lower_expr(v)?;
                        let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, map, kv);
                    }
                }
                Ok(map)
            }
            Expr::Regex { pattern, flags } => {
                let flag_bits = crate::regex_engine::parse_flags_str(flags)
                    .map_err(RubyFrontendError::new)?;
                let pat_v = self.emit_sym_str(pattern);
                let flags_v = self.b.const_i64(RedValue::from_int(flag_bits as i64).0);
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_NEW, pat_v, flags_v))
            }
            Expr::Splat(inner) | Expr::DoubleSplat(inner) => self.lower_expr(inner),
            Expr::Unary(UnaryOp::Neg, inner) => {
                if let Expr::Float(f) = inner.as_ref() {
                    let neg_f = -f;
                    if let Some(rv) = RedValue::from_flonum(neg_f) {
                        return Ok(self.b.const_i64(rv.0));
                    }
                    let bits = self.b.const_i64(neg_f.to_bits() as i64);
                    return Ok(self
                        .b
                        .call_helper(ACTOR_HELPER_FLOAT_FROM_BITS, bits, self.zero));
                }
                let v = self.lower_expr(inner)?;
                if self.expr_is_known_int(inner) {
                    return Ok(self.b.sub(self.two_raw, v));
                }
                let tag_bit = self.b.bit_and(v, self.one_raw);
                let l_int = self.b.new_label();
                let l_float = self.b.new_label();
                let l_done = self.b.new_label();
                let out = self.b.new_vreg();
                self.b.branch_eq(tag_bit, self.one_raw, l_int, l_float);

                self.b.bind_label(l_int);
                let negated = self.b.sub(self.two_raw, v);
                self.b.mov(out, negated);
                self.b.jump(l_done);

                self.b.bind_label(l_float);
                let fsub = self.b.call_helper(ACTOR_HELPER_RUBY_SUB, self.one_raw, v);
                self.b.mov(out, fsub);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
            }
            Expr::Unary(UnaryOp::BitNot, inner) => {
                let v = self.lower_expr(inner)?;
                Ok(self.b.sub(self.zero, v))
            }
            Expr::Unary(UnaryOp::Not, inner) => {
                let v = self.lower_expr(inner)?;
                let l_t = self.b.new_label();
                let l_f = self.b.new_label();
                let l_end = self.b.new_label();
                let out = self.b.new_vreg();
                self.branch_on_ruby_truthy(v, l_t, l_f);
                self.b.bind_label(l_t);
                self.b.mov(out, self.v_false);
                self.b.jump(l_end);
                self.b.bind_label(l_f);
                self.b.mov(out, self.v_true);
                self.b.jump(l_end);
                self.b.bind_label(l_end);
                Ok(out)
            }
            Expr::Binary(BinOp::And, lhs, rhs) => {
                let lv = self.lower_expr(lhs)?;
                let l_rhs = self.b.new_label();
                let l_short = self.b.new_label();
                let l_end = self.b.new_label();
                let out = self.b.new_vreg();
                self.branch_on_ruby_truthy(lv, l_rhs, l_short);
                self.b.bind_label(l_rhs);
                let rv = self.lower_expr(rhs)?;
                self.b.mov(out, rv);
                self.b.jump(l_end);
                self.b.bind_label(l_short);
                self.b.mov(out, lv);
                self.b.jump(l_end);
                self.b.bind_label(l_end);
                Ok(out)
            }
            Expr::Binary(BinOp::Or, lhs, rhs) => {
                let lv = self.lower_expr(lhs)?;
                let l_short = self.b.new_label();
                let l_rhs = self.b.new_label();
                let l_end = self.b.new_label();
                let out = self.b.new_vreg();
                self.branch_on_ruby_truthy(lv, l_short, l_rhs);
                self.b.bind_label(l_short);
                self.b.mov(out, lv);
                self.b.jump(l_end);
                self.b.bind_label(l_rhs);
                let rv = self.lower_expr(rhs)?;
                self.b.mov(out, rv);
                self.b.jump(l_end);
                self.b.bind_label(l_end);
                Ok(out)
            }
            Expr::Binary(op, lhs, rhs) => {
                let lv = self.lower_expr(lhs)?;
                let rv = self.lower_expr(rhs)?;
                self.lower_binop(*op, lv, rv, Some((lhs, rhs)))
            }
            Expr::Index(target, key) => {
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                Ok(self.b.call_helper(ACTOR_HELPER_INDEX_GET, tv, kv))
            }
            Expr::IndexCompoundAssign {
                target,
                key,
                op,
                value,
            } => {
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                let old_v = self.b.call_helper(ACTOR_HELPER_INDEX_GET, tv, kv);
                let rhs = self.lower_expr(value)?;
                let new_v = self.lower_binop(*op, old_v, rhs, None)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, new_v, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_INDEX_SET, tv, kv);
                Ok(new_v)
            }
            Expr::Defined(inner) => match inner.as_ref() {
                Expr::Ivar(name) => {
                    let Some(&self_v) = self.locals.get("self") else {
                        return Ok(self.nil);
                    };
                    let key_v = if let Some(slot_idx) = self.current_ivar_slot(name) {
                        self.b.const_i64(RedValue::from_int(slot_idx as i64).0)
                    } else {
                        self.emit_sym_imm(name)
                    };
                    let is_def = self
                        .b
                        .call_helper(ACTOR_HELPER_OBJ_IVAR_DEFINED, self_v, key_v);
                    let ivar_str = self.emit_sym_str("instance-variable");
                    Ok(self
                        .b
                        .select(SelectCond::Eq, is_def, self.v_true, ivar_str, self.nil))
                }
                Expr::Var(name) => {
                    if self.locals.contains_key(name) {
                        Ok(self.emit_sym_str("local-variable"))
                    } else if self.layout.fn_sigs.contains_key(name)
                        || self.current_class.as_ref().is_some_and(|c| {
                            let key = if self.in_class_method {
                                format!("self.{name}")
                            } else {
                                name.clone()
                            };
                            self.layout.class_sigs.contains_key(&(c.clone(), key))
                        })
                    {
                        Ok(self.emit_sym_str("method"))
                    } else {
                        Ok(self.nil)
                    }
                }
                Expr::Const(name) => {
                    if self.is_known_constant(name) {
                        Ok(self.emit_sym_str("constant"))
                    } else {
                        Ok(self.nil)
                    }
                }
                _ => Ok(self.emit_sym_str("expression")),
            },
            Expr::Range {
                start,
                end,
                exclusive,
            } => {
                let sv = self.lower_expr(start)?;
                let ev = self.lower_expr(end)?;
                let helper = if *exclusive {
                    ACTOR_HELPER_RANGE_NEW_EXCL
                } else {
                    ACTOR_HELPER_RANGE_NEW
                };
                Ok(self.b.call_helper(helper, sv, ev))
            }
            Expr::Call {
                name,
                args,
                kw_args,
                block,
                block_arg,
            } => self.lower_call(name, args, kw_args, block.as_ref(), block_arg.as_deref()),
            Expr::Lambda { closure_id, .. } => self.lower_closure_alloc(*closure_id),
            Expr::Yield(args) => {
                let blk = self
                    .b
                    .call_helper(ACTOR_HELPER_BLOCK_CURRENT, self.zero, self.zero);
                let l_ok = self.b.new_label();
                let l_err = self.b.new_label();
                self.b.branch_eq(blk, self.nil, l_err, l_ok);

                self.b.bind_label(l_err);
                let err_msg = self.emit_sym_str("LocalJumpError: no block given (yield)");
                let _ = self.b.call_helper(ACTOR_HELPER_RAISE, err_msg, self.zero);
                self.emit_unwind_check();
                let out = self.b.new_vreg();
                self.b.mov(out, self.nil);

                self.b.bind_label(l_ok);
                let mut arg_regs = Vec::with_capacity(args.len());
                for a in args {
                    arg_regs.push(self.lower_expr(a)?);
                }
                let r = self.call_closure_vreg(blk, &arg_regs);
                self.b.mov(out, r);
                Ok(out)
            }
            Expr::BlockGiven => {
                let blk = self
                    .b
                    .call_helper(ACTOR_HELPER_BLOCK_CURRENT, self.zero, self.zero);
                Ok(self
                    .b
                    .select(SelectCond::Eq, blk, self.nil, self.v_false, self.v_true))
            }
            Expr::NewObject {
                class_name,
                args,
                kw_args,
            } => self.lower_new_object(class_name, args, kw_args),
            Expr::MethodCall {
                receiver,
                method,
                args,
                kw_args,
                block,
                block_arg,
            } => self.lower_method_call(
                receiver,
                method,
                args,
                kw_args,
                block.as_ref(),
                block_arg.as_deref(),
            ),
            Expr::SafeCall {
                receiver,
                method,
                args,
                kw_args,
                block,
                block_arg,
            } => {
                fn is_always_nil(e: &Expr) -> bool {
                    match e {
                        Expr::Nil => true,
                        Expr::SafeCall { receiver, .. } => is_always_nil(receiver),
                        _ => false,
                    }
                }
                if is_always_nil(receiver) {
                    return Ok(self.nil);
                }
                let recv_class = self.infer_expr_class(receiver);
                let rv = self.lower_expr(receiver)?;
                let out = self.b.new_vreg();
                let l_nil = self.b.new_label();
                let l_call = self.b.new_label();
                let l_done = self.b.new_label();
                self.b.branch_eq(rv, self.nil, l_nil, l_call);
                self.b.bind_label(l_nil);
                self.b.mov(out, self.nil);
                self.b.jump(l_done);
                self.b.bind_label(l_call);
                let res = self.lower_method_call_on_vreg(
                    recv_class,
                    rv,
                    method,
                    args,
                    kw_args,
                    block.as_ref(),
                    block_arg.as_deref(),
                )?;
                self.b.mov(out, res);
                self.b.jump(l_done);
                self.b.bind_label(l_done);
                Ok(out)
            }
            Expr::Super {
                explicit_args,
                kw_args,
                block,
                block_arg,
            } => {
                let cls = self
                    .current_class
                    .clone()
                    .ok_or_else(|| RubyFrontendError::new("'super' used outside class method"))?;
                let target = self.current_super_target.clone().ok_or_else(|| {
                    RubyFrontendError::new(format!(
                        "no superclass method to call via 'super' in {cls}"
                    ))
                })?;
                let sig = self
                    .layout
                    .class_sigs
                    .get(&(cls.clone(), target))
                    .cloned()
                    .ok_or_else(|| {
                        RubyFrontendError::new(format!("internal error: missing super target"))
                    })?;
                let self_v = *self
                    .locals
                    .get("self")
                    .ok_or_else(|| RubyFrontendError::new("missing self"))?;
                let (arg_regs, kw_regs) = if let Some(args) = explicit_args {
                    let mut a_regs = Vec::with_capacity(args.len());
                    for a in args {
                        a_regs.push(self.lower_expr(a)?);
                    }
                    let mut k_regs = Vec::with_capacity(kw_args.len());
                    for (k, v) in kw_args {
                        k_regs.push((k.clone(), self.lower_expr(v)?));
                    }
                    (a_regs, k_regs)
                } else {
                    let params = self.current_fn_params.clone();
                    let kw_params = self.current_fn_kw_params.clone();
                    let mut a_regs = Vec::with_capacity(params.len());
                    for p in &params {
                        a_regs.push(self.read_local_var(&p.name)?);
                    }
                    let mut k_regs = Vec::with_capacity(kw_params.len());
                    for kp in &kw_params {
                        k_regs.push((kp.name.clone(), self.read_local_var(&kp.name)?));
                    }
                    (a_regs, k_regs)
                };
                let blk_v = if block.is_some() || block_arg.is_some() {
                    self.eval_block_opt(block.as_ref(), block_arg.as_deref())?
                } else {
                    Some(
                        self.b
                            .call_helper(ACTOR_HELPER_BLOCK_CURRENT, self.zero, self.zero),
                    )
                };
                self.call_sig_slot(
                    &format!("{cls}#super"),
                    &sig,
                    Some(self_v),
                    &arg_regs,
                    &kw_regs,
                    blk_v,
                )
            }
            Expr::If {
                cond,
                then_body,
                else_body,
            } => self.lower_if(cond, then_body, else_body),
            Expr::Case {
                subject,
                whens,
                else_body,
            } => self.lower_case(subject, whens, else_body),
            Expr::Begin {
                body,
                rescue_var,
                rescue_body,
                ensure_body,
            } => self.lower_begin(body, rescue_var.as_deref(), rescue_body, ensure_body),
        }
    }

    fn lower_builtin_call(&mut self, name: &str, args: &[Expr]) -> Result<VReg, RubyFrontendError> {
        match name {
            "spawn" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(RubyFrontendError::new(
                        "spawn expects 1 or 2 arguments: spawn(:fn_name, init_state)",
                    ));
                }
                let slot_id = match &args[0] {
                    Expr::Sym(s) => self.resolve_slot_target(s)?,
                    _ => {
                        return Err(RubyFrontendError::new(
                            "spawn first argument must be a symbol like :worker",
                        ))
                    }
                };
                let init_v = if args.len() == 2 {
                    self.lower_expr(&args[1])?
                } else {
                    self.nil
                };
                let slot_v = self.emit_slot_id_raw(slot_id);
                let raw_pid = self.b.call_helper(ACTOR_HELPER_SPAWN, slot_v, init_v);
                Ok(self.emit_tag_pid(raw_pid))
            }
            "send" => {
                if args.len() != 2 {
                    return Err(RubyFrontendError::new("send expects (pid, value)"));
                }
                let pid = self.lower_expr(&args[0])?;
                let val = self.lower_expr(&args[1])?;
                let ok = self.b.call_helper(ACTOR_HELPER_SEND, pid, val);
                Ok(self
                    .b
                    .select(SelectCond::Ne, ok, self.zero, self.v_true, self.v_false))
            }
            "send_after" => {
                if args.len() != 3 {
                    return Err(RubyFrontendError::new(
                        "send_after expects (pid, delay_ms, value)",
                    ));
                }
                let pid = self.lower_expr(&args[0])?;
                let delay = self.lower_expr(&args[1])?;
                let val = self.lower_expr(&args[2])?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, val, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_SEND_AFTER, delay, pid))
            }
            "self_pid" => {
                if !args.is_empty() {
                    return Err(RubyFrontendError::new("self_pid takes 0 arguments"));
                }
                let raw_pid = self
                    .b
                    .call_helper(ACTOR_HELPER_SELF_PID, self.zero, self.zero);
                Ok(self.emit_tag_pid(raw_pid))
            }
            "sender_pid" => {
                if !args.is_empty() {
                    return Err(RubyFrontendError::new("sender_pid takes 0 arguments"));
                }
                let raw_pid = self.b.param(2);
                Ok(self.emit_tag_pid(raw_pid))
            }
            "tcp_listen" => {
                if args.len() != 2 {
                    return Err(RubyFrontendError::new(
                        "tcp_listen expects (port, :handler_fn)",
                    ));
                }
                let port = self.lower_expr(&args[0])?;
                let slot_id = match &args[1] {
                    Expr::Sym(s) => self.resolve_slot_target(s)?,
                    _ => {
                        return Err(RubyFrontendError::new(
                            "tcp_listen second argument must be a handler symbol like :on_conn",
                        ))
                    }
                };
                let slot_v = self.emit_slot_id_fixnum(slot_id);
                Ok(self.b.call_helper(ACTOR_HELPER_TCP_LISTEN, port, slot_v))
            }
            "tls_listen" => {
                if args.len() != 4 {
                    return Err(RubyFrontendError::new(
                        "tls_listen expects (port, cert_path, key_path, :handler_fn)",
                    ));
                }
                let port = self.lower_expr(&args[0])?;
                let cert_path = self.lower_expr(&args[1])?;
                let key_path = self.lower_expr(&args[2])?;
                let slot_id = match &args[3] {
                    Expr::Sym(s) => self.resolve_slot_target(s)?,
                    _ => {
                        return Err(RubyFrontendError::new(
                            "tls_listen fourth argument must be a handler symbol like :on_conn",
                        ))
                    }
                };
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, cert_path, self.zero);
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, key_path, self.zero);
                let slot_v = self.emit_slot_id_fixnum(slot_id);
                Ok(self.b.call_helper(ACTOR_HELPER_TLS_LISTEN, port, slot_v))
            }
            "tcp_local_port" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("tcp_local_port expects (sock_id)"));
                }
                let sid = self.lower_expr(&args[0])?;
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_TCP_LOCAL_PORT, sid, self.zero))
            }
            "tcp_write" => {
                if args.len() != 2 {
                    return Err(RubyFrontendError::new("tcp_write expects (sock_id, data)"));
                }
                let sid = self.lower_expr(&args[0])?;
                let data = self.lower_expr(&args[1])?;
                Ok(self.b.call_helper(ACTOR_HELPER_TCP_WRITE, sid, data))
            }
            "tcp_close" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("tcp_close expects (sock_id)"));
                }
                let sid = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_TCP_CLOSE, sid, self.zero))
            }
            "tcp_connect" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new(
                        "tcp_connect expects (\"host:port\")",
                    ));
                }
                let addr = self.lower_expr(&args[0])?;
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_TCP_CONNECT, addr, self.zero))
            }
            "nif_call" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(RubyFrontendError::new(
                        "nif_call expects (name, args_array?)",
                    ));
                }
                let n = self.lower_expr(&args[0])?;
                let a = if args.len() == 2 {
                    self.lower_expr(&args[1])?
                } else {
                    self.nil
                };
                Ok(self.b.call_helper(ACTOR_HELPER_NIF_CALL_SYNC, n, a))
            }
            "nif_call_async" => {
                if args.len() < 2 || args.len() > 3 {
                    return Err(RubyFrontendError::new(
                        "nif_call_async expects (name, args_array, tag?)",
                    ));
                }
                let n = self.lower_expr(&args[0])?;
                let a = self.lower_expr(&args[1])?;
                let tag = if args.len() == 3 {
                    self.lower_expr(&args[2])?
                } else {
                    self.nil
                };
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, tag, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_NIF_CALL_ASYNC, n, a))
            }
            "port_call" => {
                if args.len() < 2 || args.len() > 4 {
                    return Err(RubyFrontendError::new(
                        "port_call expects (pool, op, payload?, timeout_ms?)",
                    ));
                }
                let pool = self.lower_expr(&args[0])?;
                let op = self.lower_expr(&args[1])?;
                let payload = if args.len() >= 3 {
                    self.lower_expr(&args[2])?
                } else {
                    self.nil
                };
                let timeout = if args.len() == 4 {
                    self.lower_expr(&args[3])?
                } else {
                    self.nil
                };
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, timeout, self.zero);
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, payload, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_PORT_CALL, pool, op))
            }
            "port_call_async" => {
                if args.len() < 4 || args.len() > 5 {
                    return Err(RubyFrontendError::new(
                        "port_call_async expects (pool, op, payload, tag, timeout_ms?)",
                    ));
                }
                let pool = self.lower_expr(&args[0])?;
                let op = self.lower_expr(&args[1])?;
                let payload = self.lower_expr(&args[2])?;
                let tag = self.lower_expr(&args[3])?;
                let timeout = if args.len() == 5 {
                    self.lower_expr(&args[4])?
                } else {
                    self.nil
                };
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, timeout, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, tag, self.zero);
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, payload, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_PORT_CALL_ASYNC, pool, op))
            }
            "register" => {
                if args.len() != 2 {
                    return Err(RubyFrontendError::new("register expects (:name, pid)"));
                }
                let sym = self.lower_expr(&args[0])?;
                let pid = self.lower_expr(&args[1])?;
                Ok(self.b.call_helper(ACTOR_HELPER_REGISTER, sym, pid))
            }
            "whereis" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("whereis expects (:name)"));
                }
                let sym = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_WHEREIS, sym, self.zero))
            }
            "spawn_supervised" => {
                if args.len() != 3 {
                    return Err(RubyFrontendError::new(
                        "spawn_supervised expects (:fn_name, init_state, max_restarts)",
                    ));
                }
                let slot_id = match &args[0] {
                    Expr::Sym(s) => self.resolve_slot_target(s)?,
                    _ => {
                        return Err(RubyFrontendError::new(
                            "spawn_supervised first argument must be a symbol like :worker",
                        ))
                    }
                };
                let init_v = self.lower_expr(&args[1])?;
                let max_r = self.lower_expr(&args[2])?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, max_r, self.zero);
                let slot_v = self.emit_slot_id_raw(slot_id);
                let raw_pid = self
                    .b
                    .call_helper(ACTOR_HELPER_SPAWN_SUPERVISED, slot_v, init_v);
                Ok(self.emit_tag_pid(raw_pid))
            }
            "crash" => {
                if args.len() > 1 {
                    return Err(RubyFrontendError::new("crash expects 0 or 1 integer arg"));
                }
                let code = if let Some(a) = args.first() {
                    let v = self.lower_expr(a)?;
                    self.b.sar_imm(v, 1)
                } else {
                    self.b.const_i64(-1)
                };
                Ok(self.b.call_helper(ACTOR_HELPER_CRASH, code, self.zero))
            }
            "http_parse_stream" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("http_parse_stream expects (arg)"));
                }
                let raw = self.lower_expr(&args[0])?;
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_HTTP_PARSE_STREAM, raw, self.zero))
            }
            "http_parse_request" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("http_parse_request expects (arg)"));
                }
                let raw = self.lower_expr(&args[0])?;
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_HTTP_PARSE_REQUEST, raw, self.zero))
            }
            "env_get" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new(format!("{name} expects (arg)")));
                }
                let raw = self.lower_expr(&args[0])?;
                let nif_name = self.emit_sym_str(name);
                let arr = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, raw);
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_NIF_CALL_SYNC, nif_name, arr))
            }
            "type_of" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("type_of expects (val)"));
                }
                let val = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_TYPE_OF, val, self.zero))
            }
            "link" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("link expects (pid)"));
                }
                let pid = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_LINK, pid, self.zero))
            }
            "trap_exit" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("trap_exit expects (bool)"));
                }
                let flag = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_TRAP_EXIT, flag, self.zero))
            }
            "receive" => {
                if !self.coro_enabled {
                    return Err(RubyFrontendError::new(
                        "receive is not supported inside closures/blocks; call it directly in an actor handler",
                    ));
                }
                if args.len() > 2 {
                    return Err(RubyFrontendError::new(
                        "receive expects (), (tag), or (tag, timeout_ms)",
                    ));
                }
                let filter_v = if let Some(pat) = args.first() {
                    self.lower_expr(pat)?
                } else {
                    self.nil
                };
                let timeout_v = if let Some(to) = args.get(1) {
                    self.lower_expr(to)?
                } else {
                    self.nil
                };

                let try_v = self
                    .b
                    .call_helper(ACTOR_HELPER_RECV_TRY, filter_v, self.zero);
                let undef_v = self.b.const_i64(RED_UNDEF);
                let l_suspend = self.b.new_label();
                let l_fast_hit = self.b.new_label();
                let l_do_suspend = self.b.new_label();
                let l_timeout_zero = self.b.new_label();
                let l_resume = self.b.new_label();
                let l_after = self.b.new_label();
                let out = self.b.new_vreg();
                self.b.mov(out, self.nil);

                self.b.branch_eq(try_v, undef_v, l_suspend, l_fast_hit);

                self.b.bind_label(l_fast_hit);
                self.b.mov(out, try_v);
                self.b.jump(l_after);

                self.b.bind_label(l_suspend);
                let frame = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                let resume_id = self.coro_resume_points.len() as i64;
                let rid_v = self.b.const_i64(RedValue::from_int(resume_id).0);
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, frame, rid_v);
                for lname in &self.coro_locals {
                    let lv = self.locals[lname];
                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, frame, lv);
                }
                let _ = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARG, timeout_v, self.zero);
                let did_suspend = self
                    .b
                    .call_helper(ACTOR_HELPER_CORO_SUSPEND, frame, filter_v);
                self.b
                    .branch_eq(did_suspend, self.v_true, l_do_suspend, l_timeout_zero);

                self.b.bind_label(l_do_suspend);
                self.b.mov(self.ret_val, self.nil);
                self.b.jump(self.ret_label);

                self.b.bind_label(l_timeout_zero);
                self.b.mov(out, self.nil);
                self.b.jump(l_after);

                self.b.bind_label(l_resume);
                let rescue_depth = self.rescue_stack.len();
                for _ in 0..rescue_depth {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_ENTER, self.zero, self.zero);
                }
                let resumed_val = self.b.param(1);
                self.b.mov(out, resumed_val);
                self.b.jump(l_after);

                self.coro_resume_points
                    .push((resume_id, l_resume, rescue_depth));
                self.b.bind_label(l_after);
                Ok(out)
            }
            "monitor" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("monitor expects (pid)"));
                }
                let pid = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_MONITOR, pid, self.zero))
            }
            "node_connect" => {
                if args.len() != 1 {
                    return Err(RubyFrontendError::new("node_connect expects (addr)"));
                }
                let addr = self.lower_expr(&args[0])?;
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_NODE_CONNECT, addr, self.zero))
            }
            "whereis_remote" => {
                if args.len() != 2 {
                    return Err(RubyFrontendError::new(
                        "whereis_remote expects (node_name, :name)",
                    ));
                }
                let node_v = self.lower_expr(&args[0])?;
                let reg_v = self.lower_expr(&args[1])?;
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_WHEREIS_REMOTE, node_v, reg_v))
            }
            "node_self" => {
                if !args.is_empty() {
                    return Err(RubyFrontendError::new("node_self takes 0 arguments"));
                }
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_NODE_SELF, self.zero, self.zero))
            }
            "nodes" => {
                if !args.is_empty() {
                    return Err(RubyFrontendError::new("nodes takes 0 arguments"));
                }
                Ok(self.b.call_helper(ACTOR_HELPER_NODES, self.zero, self.zero))
            }
            "puts" => {
                if args.is_empty() {
                    return Ok(self.b.call_helper(ACTOR_HELPER_PUTS, self.nil, self.zero));
                }
                for a in args {
                    let v = self.lower_expr(a)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_PUTS, v, self.zero);
                }
                Ok(self.nil)
            }
            _ => Err(RubyFrontendError::new(format!("unknown call '{name}'"))),
        }
    }

    fn lower_call(
        &mut self,
        name: &str,
        args: &[Expr],
        kw_args: &[(String, Expr)],
        block: Option<&Block>,
        block_arg: Option<&Expr>,
    ) -> Result<VReg, RubyFrontendError> {
        if block.is_none()
            && block_arg.is_none()
            && kw_args.is_empty()
            && matches!(
                name,
                "spawn"
                    | "send"
                    | "send_after"
                    | "self_pid"
                    | "sender_pid"
                    | "tcp_listen"
                    | "tls_listen"
                    | "tcp_local_port"
                    | "tcp_write"
                    | "tcp_close"
                    | "tcp_connect"
                    | "nif_call"
                    | "nif_call_async"
                    | "port_call"
                    | "port_call_async"
                    | "register"
                    | "whereis"
                    | "spawn_supervised"
                    | "crash"
                    | "http_parse_request"
                    | "http_parse_stream"
                    | "env_get"
                    | "type_of"
                    | "link"
                    | "trap_exit"
                    | "receive"
                    | "monitor"
                    | "node_connect"
                    | "whereis_remote"
                    | "node_self"
                    | "nodes"
                    | "puts"
            )
        {
            return self.lower_builtin_call(name, args);
        }

        if let Some(cls) = self.current_class.clone() {
            if self.in_class_method {
                if name == "new" && block.is_none() && block_arg.is_none() {
                    return self.lower_new_object(&cls, args, kw_args);
                }
                let key = format!("self.{name}");
                if let Some(sig) = self.layout.class_sigs.get(&(cls.clone(), key)).cloned() {
                    let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
                        || kw_args.iter().any(|(k, v)| k == "**" || matches!(v, Expr::DoubleSplat(_)));
                    let blk_v = self.eval_block_opt(block, block_arg)?;
                    let self_v = *self
                        .locals
                        .get("self")
                        .ok_or_else(|| RubyFrontendError::new("missing self"))?;
                    if has_splat {
                        let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
                        return self.call_sig_slot_splat(&sig, Some(self_v), pos_arr, kw_map, blk_v);
                    }
                    let mut arg_regs = Vec::with_capacity(args.len());
                    for a in args {
                        arg_regs.push(self.lower_expr(a)?);
                    }
                    let mut kw_regs = Vec::with_capacity(kw_args.len());
                    for (k, v) in kw_args {
                        kw_regs.push((k.clone(), self.lower_expr(v)?));
                    }
                    return self.call_sig_slot(
                        &format!("{cls}.self.{name}"),
                        &sig,
                        Some(self_v),
                        &arg_regs,
                        &kw_regs,
                        blk_v,
                    );
                }
            } else if let Some(sig) = self.layout.class_sigs.get(&(cls.clone(), name.to_string())).cloned() {
                let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
                    || kw_args.iter().any(|(k, v)| k == "**" || matches!(v, Expr::DoubleSplat(_)));
                let blk_v = self.eval_block_opt(block, block_arg)?;
                let self_v = *self
                    .locals
                    .get("self")
                    .ok_or_else(|| RubyFrontendError::new("missing self"))?;
                if has_splat {
                    let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
                    return self.call_sig_slot_splat(&sig, Some(self_v), pos_arr, kw_map, blk_v);
                }
                let mut arg_regs = Vec::with_capacity(args.len());
                for a in args {
                    arg_regs.push(self.lower_expr(a)?);
                }
                let mut kw_regs = Vec::with_capacity(kw_args.len());
                for (k, v) in kw_args {
                    kw_regs.push((k.clone(), self.lower_expr(v)?));
                }
                return self.call_sig_slot(
                    &format!("{cls}#{name}"),
                    &sig,
                    Some(self_v),
                    &arg_regs,
                    &kw_regs,
                    blk_v,
                );
            }
        }

        if let Some(sig) = self.layout.fn_sigs.get(name).cloned() {
            let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
                || kw_args.iter().any(|(k, v)| k == "**" || matches!(v, Expr::DoubleSplat(_)));
            let blk_v = self.eval_block_opt(block, block_arg)?;
            if has_splat {
                let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
                return self.call_sig_slot_splat(&sig, None, pos_arr, kw_map, blk_v);
            }
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(self.lower_expr(a)?);
            }
            let mut kw_regs = Vec::with_capacity(kw_args.len());
            for (k, v) in kw_args {
                kw_regs.push((k.clone(), self.lower_expr(v)?));
            }
            return self.call_sig_slot(name, &sig, None, &arg_regs, &kw_regs, blk_v);
        }

        Err(RubyFrontendError::new(format!(
            "undefined method or function '{name}'"
        )))
    }

    fn emit_range_probe(&mut self, rv: VReg) -> (VReg, VReg) {
        let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, rv, self.zero);
        let range_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_RANGE).0);
        let range_start = self.b.new_vreg();
        self.b.mov(range_start, self.zero);
        let is_range = self.b.new_vreg();
        self.b.mov(is_range, self.v_false);
        let l_rinit = self.b.new_label();
        let l_rdone = self.b.new_label();
        self.b.branch_eq(tv, range_tag, l_rinit, l_rdone);
        self.b.bind_label(l_rinit);
        let rs = self
            .b
            .call_helper(ACTOR_HELPER_RANGE_BOUNDS, rv, self.one_raw);
        self.b.mov(range_start, rs);
        self.b.mov(is_range, self.v_true);
        self.b.jump(l_rdone);
        self.b.bind_label(l_rdone);
        (is_range, range_start)
    }

    fn emit_seq_elem(&mut self, rv: VReg, i_reg: VReg, is_range: VReg, range_start: VReg) -> VReg {
        let elem = self.b.new_vreg();
        let l_rng = self.b.new_label();
        let l_idx = self.b.new_label();
        let l_done = self.b.new_label();
        self.b.branch_eq(is_range, self.v_true, l_rng, l_idx);
        self.b.bind_label(l_rng);
        let s_sum = self.b.add(range_start, i_reg);
        let tagged_e = self.b.sub(s_sum, self.one_raw);
        self.b.mov(elem, tagged_e);
        self.b.jump(l_done);
        self.b.bind_label(l_idx);
        let idx_e = self.b.call_helper(ACTOR_HELPER_INDEX_GET, rv, i_reg);
        self.b.mov(elem, idx_e);
        self.b.jump(l_done);
        self.b.bind_label(l_done);
        elem
    }

    fn lower_iterator_block(
        &mut self,
        rv: VReg,
        method: &str,
        block: &Block,
    ) -> Result<VReg, RubyFrontendError> {
        let is_times = method == "times";
        let (is_range, range_start) = if is_times {
            (self.v_false, self.zero)
        } else {
            self.emit_range_probe(rv)
        };
        let bound_v = if is_times {
            rv
        } else {
            self.b.call_helper(ACTOR_HELPER_LEN, rv, self.zero)
        };
        let out_arr = match method {
            "map" | "select" => self
                .b
                .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero),
            _ => rv,
        };

        let i_reg = self.b.new_vreg();
        self.b.mov(i_reg, self.one_raw); // tagged Fixnum(0)
        let l_head = self.b.new_label();
        let l_body = self.b.new_label();
        let l_continue = self.b.new_label();
        let l_exit = self.b.new_label();
        let before_vc = self.var_classes.clone();

        let param_name = block.params.first().map(|p| p.name.clone());
        let prev_param = param_name
            .as_ref()
            .and_then(|p| self.locals.get(p).copied().map(|v| (p.clone(), v)));
        let was_boxed = param_name
            .as_ref()
            .is_some_and(|p| self.boxed_locals.remove(p));
        let param_v = if let Some(ref p) = param_name {
            let v = self.b.new_vreg();
            self.b.mov(v, self.nil);
            self.locals.insert(p.clone(), v);
            self.var_classes.remove(p);
            Some(v)
        } else {
            None
        };

        self.b.bind_label(l_head);
        self.b.branch_lt(i_reg, bound_v, l_body, l_exit);

        self.b.bind_label(l_body);
        let elem = if is_times {
            i_reg
        } else {
            self.emit_seq_elem(rv, i_reg, is_range, range_start)
        };
        if let Some(pv) = param_v {
            self.b.mov(pv, elem);
        }
        self.loop_stack.push(LoopFrame {
            next_label: l_continue,
            break_label: l_exit,
            rescue_depth: self.rescue_stack.len(),
        });
        let body_val = self.lower_stmts(&block.body)?;
        self.loop_stack.pop();
        match method {
            "map" => {
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, out_arr, body_val);
            }
            "select" => {
                let l_keep = self.b.new_label();
                let l_skip = self.b.new_label();
                self.branch_on_ruby_truthy(body_val, l_keep, l_skip);
                self.b.bind_label(l_keep);
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, out_arr, elem);
                self.b.jump(l_skip);
                self.b.bind_label(l_skip);
            }
            _ => {}
        }
        self.b.jump(l_continue);

        self.b.bind_label(l_continue);
        let next_i = self.b.add(i_reg, self.two_raw);
        self.b.mov(i_reg, next_i);
        self.b.jump(l_head);

        self.b.bind_label(l_exit);
        self.var_classes = Self::intersect_var_classes(&before_vc, &self.var_classes);

        if let Some(ref p) = param_name {
            if let Some((_, prev_v)) = prev_param {
                self.locals.insert(p.clone(), prev_v);
            } else {
                self.locals.remove(p);
            }
            if was_boxed {
                self.boxed_locals.insert(p.clone());
            }
        }
        Ok(out_arr)
    }

    fn lower_downto_block(
        &mut self,
        start_v: VReg,
        limit_expr: &Expr,
        block: &Block,
    ) -> Result<VReg, RubyFrontendError> {
        let limit_v = self.lower_expr(limit_expr)?;
        let i_reg = self.b.new_vreg();
        self.b.mov(i_reg, start_v);
        let l_head = self.b.new_label();
        let l_body = self.b.new_label();
        let l_continue = self.b.new_label();
        let l_exit = self.b.new_label();
        let before_vc = self.var_classes.clone();

        let param_name = block.params.first().map(|p| p.name.clone());
        let prev_param = param_name
            .as_ref()
            .and_then(|p| self.locals.get(p).copied().map(|v| (p.clone(), v)));
        let was_boxed = param_name
            .as_ref()
            .is_some_and(|p| self.boxed_locals.remove(p));
        let param_v = if let Some(ref p) = param_name {
            let v = self.b.new_vreg();
            self.b.mov(v, self.nil);
            self.locals.insert(p.clone(), v);
            self.var_classes.remove(p);
            Some(v)
        } else {
            None
        };

        self.b.bind_label(l_head);
        // Continue while i_reg >= limit_v (i.e. exit when i_reg < limit_v)
        self.b.branch_lt(i_reg, limit_v, l_exit, l_body);

        self.b.bind_label(l_body);
        if let Some(pv) = param_v {
            self.b.mov(pv, i_reg);
        }
        self.loop_stack.push(LoopFrame {
            next_label: l_continue,
            break_label: l_exit,
            rescue_depth: self.rescue_stack.len(),
        });
        let _ = self.lower_stmts(&block.body)?;
        self.loop_stack.pop();
        self.b.jump(l_continue);

        self.b.bind_label(l_continue);
        let next_i = self.b.sub(i_reg, self.two_raw);
        self.b.mov(i_reg, next_i);
        self.b.jump(l_head);

        self.b.bind_label(l_exit);
        self.var_classes = Self::intersect_var_classes(&before_vc, &self.var_classes);

        if let Some(ref p) = param_name {
            if let Some((_, prev_v)) = prev_param {
                self.locals.insert(p.clone(), prev_v);
            } else {
                self.locals.remove(p);
            }
            if was_boxed {
                self.boxed_locals.insert(p.clone());
            }
        }
        Ok(start_v)
    }

    fn lower_send_dynamic(
        &mut self,
        rv: VReg,
        args: &[Expr],
        kw_args: &[(String, Expr)],
        block: Option<&Block>,
        block_arg: Option<&Expr>,
    ) -> Result<VReg, RubyFrontendError> {
        if args.is_empty() {
            return Err(RubyFrontendError::new(
                "wrong number of arguments (0 for 1+) for '__send__'",
            ));
        }
        let mname_v = self.lower_expr(&args[0])?;
        let rest_args = &args[1..];
        let blk_v = self.eval_block_opt(block, block_arg)?.unwrap_or(self.nil);

        // Zero-copy pass-through when forwarding a single `*arg` splat with no kwargs.
        let (pos_arr, kw_map) = if rest_args.is_empty() && kw_args.is_empty() {
            (self.nil, self.nil)
        } else if rest_args.len() == 1 && kw_args.is_empty() {
            if let Expr::Splat(inner) = &rest_args[0] {
                let sv = self.lower_expr(inner)?;
                (sv, self.nil)
            } else {
                let (pa, km) = self.lower_args_with_splats(rest_args, kw_args)?;
                (pa, km.unwrap_or(self.nil))
            }
        } else {
            let (pa, km) = self.lower_args_with_splats(rest_args, kw_args)?;
            (pa, km.unwrap_or(self.nil))
        };

        let _ = self
            .b
            .call_helper(ACTOR_HELPER_PUSH_ARG, pos_arr, self.zero);
        let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, kw_map, self.zero);
        let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, blk_v, self.zero);
        let out = self
            .b
            .call_helper(ACTOR_HELPER_DYNAMIC_SEND, rv, mname_v);
        self.emit_unwind_check();
        Ok(out)
    }

    fn lower_closure_enumerable(
        &mut self,
        rv: VReg,
        method: &str,
        args: &[Expr],
        blk_v: VReg,
    ) -> Result<VReg, RubyFrontendError> {
        if method == "each" && args.is_empty() {
            let map_tag = self.b.const_i64(RedValue::from_int(9).0); // RED_TYPE_MAP
            let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, rv, self.zero);
            let l_map = self.b.new_label();
            let l_arr = self.b.new_label();
            let l_end = self.b.new_label();
            self.b.branch_eq(tv, map_tag, l_map, l_arr);

            self.b.bind_label(l_map);
            let mlen = self.b.call_helper(ACTOR_HELPER_LEN, rv, self.zero);
            let mi = self.b.new_vreg();
            self.b.mov(mi, self.one_raw);
            let lm_head = self.b.new_label();
            let lm_body = self.b.new_label();
            self.b.bind_label(lm_head);
            self.b.branch_lt(mi, mlen, lm_body, l_end);
            self.b.bind_label(lm_body);
            let k = self.b.call_helper(ACTOR_HELPER_MAP_ENTRY_KEY, rv, mi);
            let v = self.b.call_helper(ACTOR_HELPER_MAP_ENTRY_VAL, rv, mi);
            let _ = self.call_closure_vreg(blk_v, &[k, v]);
            let next_mi = self.b.add(mi, self.two_raw);
            self.b.mov(mi, next_mi);
            self.b.jump(lm_head);

            self.b.bind_label(l_arr);
            let (is_range, range_start) = self.emit_range_probe(rv);
            let alen = self.b.call_helper(ACTOR_HELPER_LEN, rv, self.zero);
            let ai = self.b.new_vreg();
            self.b.mov(ai, self.one_raw);
            let la_head = self.b.new_label();
            let la_body = self.b.new_label();
            self.b.bind_label(la_head);
            self.b.branch_lt(ai, alen, la_body, l_end);
            self.b.bind_label(la_body);
            let elem = self.emit_seq_elem(rv, ai, is_range, range_start);
            let _ = self.call_closure_vreg(blk_v, &[elem]);
            let next_ai = self.b.add(ai, self.two_raw);
            self.b.mov(ai, next_ai);
            self.b.jump(la_head);

            self.b.bind_label(l_end);
            return Ok(rv);
        }

        if matches!(method, "reduce" | "inject") {
            let (is_range, range_start) = self.emit_range_probe(rv);
            let bound_v = self.b.call_helper(ACTOR_HELPER_LEN, rv, self.zero);
            let out = self.b.new_vreg();
            let i_reg = self.b.new_vreg();
            let l_head = self.b.new_label();
            let l_body = self.b.new_label();
            let l_exit = self.b.new_label();
            if args.len() == 1 {
                let init_v = self.lower_expr(&args[0])?;
                self.b.mov(out, init_v);
                self.b.mov(i_reg, self.one_raw);
            } else {
                let l_nonempty = self.b.new_label();
                let l_empty = self.b.new_label();
                self.b.branch_eq(bound_v, self.one_raw, l_empty, l_nonempty);
                self.b.bind_label(l_empty);
                self.b.mov(out, self.nil);
                self.b.jump(l_exit);
                self.b.bind_label(l_nonempty);
                let first = self.emit_seq_elem(rv, self.one_raw, is_range, range_start);
                self.b.mov(out, first);
                let tagged_1 = self.b.const_i64(RedValue::from_int(1).0);
                self.b.mov(i_reg, tagged_1);
            }
            self.b.bind_label(l_head);
            self.b.branch_lt(i_reg, bound_v, l_body, l_exit);
            self.b.bind_label(l_body);
            let elem = self.emit_seq_elem(rv, i_reg, is_range, range_start);
            let acc_next = self.call_closure_vreg(blk_v, &[out, elem]);
            self.b.mov(out, acc_next);
            let next_i = self.b.add(i_reg, self.two_raw);
            self.b.mov(i_reg, next_i);
            self.b.jump(l_head);
            self.b.bind_label(l_exit);
            return Ok(out);
        }

        let is_times = method == "times";
        let (is_range, range_start) = if is_times {
            (self.v_false, self.zero)
        } else {
            self.emit_range_probe(rv)
        };
        let bound_v = if is_times {
            rv
        } else {
            self.b.call_helper(ACTOR_HELPER_LEN, rv, self.zero)
        };
        let out = self.b.new_vreg();
        match method {
            "map" | "select" | "reject" => {
                let arr = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                self.b.mov(out, arr);
            }
            "any?" => self.b.mov(out, self.v_false),
            "all?" => self.b.mov(out, self.v_true),
            "find" | "detect" => self.b.mov(out, self.nil),
            _ => self.b.mov(out, rv),
        }

        let i_reg = self.b.new_vreg();
        self.b.mov(i_reg, self.one_raw);
        let l_head = self.b.new_label();
        let l_body = self.b.new_label();
        let l_next = self.b.new_label();
        let l_exit = self.b.new_label();

        self.b.bind_label(l_head);
        self.b.branch_lt(i_reg, bound_v, l_body, l_exit);

        self.b.bind_label(l_body);
        let elem = if is_times {
            i_reg
        } else {
            self.emit_seq_elem(rv, i_reg, is_range, range_start)
        };
        let val = if method == "each_with_index" {
            self.call_closure_vreg(blk_v, &[elem, i_reg])
        } else {
            self.call_closure_vreg(blk_v, &[elem])
        };

        match method {
            "map" => {
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, out, val);
                self.b.jump(l_next);
            }
            "select" => {
                let l_keep = self.b.new_label();
                self.branch_on_ruby_truthy(val, l_keep, l_next);
                self.b.bind_label(l_keep);
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, out, elem);
                self.b.jump(l_next);
            }
            "reject" => {
                let l_keep = self.b.new_label();
                self.branch_on_ruby_truthy(val, l_next, l_keep);
                self.b.bind_label(l_keep);
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, out, elem);
                self.b.jump(l_next);
            }
            "find" | "detect" => {
                let l_hit = self.b.new_label();
                self.branch_on_ruby_truthy(val, l_hit, l_next);
                self.b.bind_label(l_hit);
                self.b.mov(out, elem);
                self.b.jump(l_exit);
            }
            "any?" => {
                let l_hit = self.b.new_label();
                self.branch_on_ruby_truthy(val, l_hit, l_next);
                self.b.bind_label(l_hit);
                self.b.mov(out, self.v_true);
                self.b.jump(l_exit);
            }
            "all?" => {
                let l_fail = self.b.new_label();
                self.branch_on_ruby_truthy(val, l_next, l_fail);
                self.b.bind_label(l_fail);
                self.b.mov(out, self.v_false);
                self.b.jump(l_exit);
            }
            _ => {
                self.b.jump(l_next);
            }
        }

        self.b.bind_label(l_next);
        let next_i = self.b.add(i_reg, self.two_raw);
        self.b.mov(i_reg, next_i);
        self.b.jump(l_head);

        self.b.bind_label(l_exit);
        Ok(out)
    }

    fn lower_new_object(
        &mut self,
        class_name: &str,
        args: &[Expr],
        kw_args: &[(String, Expr)],
    ) -> Result<VReg, RubyFrontendError> {
        if class_name == "Hash" && kw_args.is_empty() {
            return match args.len() {
                0 => Ok(self.b.call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero)),
                1 => {
                    let dv = self.lower_expr(&args[0])?;
                    Ok(self
                        .b
                        .call_helper(ACTOR_HELPER_MAP_NEW_DEFAULT, dv, self.zero))
                }
                _ => Err(RubyFrontendError::new(format!(
                    "wrong number of arguments ({} for 0..1) for Hash.new",
                    args.len()
                ))),
            };
        }
        if class_name == "Regexp" && kw_args.is_empty() && (1..=2).contains(&args.len()) {
            let pat_v = self.lower_expr(&args[0])?;
            let flags_v = if let Some(fa) = args.get(1) {
                match fa {
                    Expr::Str(fs) => {
                        let bits = crate::regex_engine::parse_flags_str(fs)
                            .map_err(RubyFrontendError::new)?;
                        self.b.const_i64(RedValue::from_int(bits as i64).0)
                    }
                    _ => self.lower_expr(fa)?,
                }
            } else {
                self.one_raw // tagged Fixnum(0)
            };
            return Ok(self.b.call_helper(ACTOR_HELPER_REGEX_NEW, pat_v, flags_v));
        }
        let mut arg_regs = Vec::with_capacity(args.len());
        for a in args {
            arg_regs.push(self.lower_expr(a)?);
        }
        let mut kw_regs = Vec::with_capacity(kw_args.len());
        for (k, v) in kw_args {
            kw_regs.push((k.clone(), self.lower_expr(v)?));
        }
        let cls_v = self.emit_sym_imm(class_name);
        let obj = if let Some(shape) = self.layout.class_shapes.get(class_name) {
            if !shape.field_syms.is_empty() {
                let shape_v = self.emit_class_shape_imm(class_name, shape.shape_id);
                self.b
                    .call_helper(ACTOR_HELPER_OBJ_NEW_SIZED, cls_v, shape_v)
            } else {
                self.b.call_helper(ACTOR_HELPER_OBJ_NEW, cls_v, self.zero)
            }
        } else {
            self.b.call_helper(ACTOR_HELPER_OBJ_NEW, cls_v, self.zero)
        };
        if let Some(init_sig) = self
            .layout
            .class_sigs
            .get(&(class_name.to_string(), "initialize".to_string()))
        {
            let _ = self.call_sig_slot(
                &format!("{class_name}#initialize"),
                init_sig,
                Some(obj),
                &arg_regs,
                &kw_regs,
                None,
            )?;
        } else if !arg_regs.is_empty() || !kw_regs.is_empty() {
            return Err(RubyFrontendError::new(format!(
                "{class_name}.new expects 0 arguments (no initialize method defined)"
            )));
        }
        Ok(obj)
    }

    fn lower_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        kw_args: &[(String, Expr)],
        block: Option<&Block>,
        block_arg: Option<&Expr>,
    ) -> Result<VReg, RubyFrontendError> {
        if let Expr::Const(cls) = receiver {
            if cls == "Regexp"
                && matches!(method, "quote" | "escape")
                && args.len() == 1
                && kw_args.is_empty()
                && block.is_none()
                && block_arg.is_none()
            {
                let sv = self.lower_expr(&args[0])?;
                return Ok(self.b.call_helper(ACTOR_HELPER_REGEX_QUOTE, sv, self.zero));
            }
            if block.is_none()
                && block_arg.is_none()
                && kw_args.is_empty()
                && matches!(cls.as_str(), "JSON" | "File" | "Dir" | "Time")
            {
                let nif_spec: Option<(&str, usize)> = match (cls.as_str(), method) {
                    ("JSON", "parse") => Some(("json_parse", 1)),
                    ("JSON", "generate") => Some(("json_generate", 1)),
                    ("File", "read") => Some(("fs_read", 1)),
                    ("File", "write") => Some(("fs_write", 2)),
                    ("File", "append") => Some(("fs_append", 2)),
                    ("File", "exist?") | ("File", "exists?") => Some(("fs_exists", 1)),
                    ("File", "delete") => Some(("fs_delete", 1)),
                    ("File", "stat") => Some(("fs_stat", 1)),
                    ("Dir", "entries") => Some(("dir_entries", 1)),
                    ("Dir", "mkdir") | ("Dir", "mkdir_p") => Some(("dir_mkdir_p", 1)),
                    ("Dir", "rmdir") => Some(("dir_rmdir", 1)),
                    ("Time", "now") | ("Time", "now_f") => Some(("time_now_f", 0)),
                    ("Time", "now_ms") => Some(("time_now_ms", 0)),
                    ("Time", "monotonic_ms") => Some(("time_monotonic_ms", 0)),
                    ("Time", "monotonic_us") => Some(("time_monotonic_us", 0)),
                    ("Time", "monotonic_ns") => Some(("time_monotonic_ns", 0)),
                    ("Time", "monotonic_f") => Some(("time_monotonic_f", 0)),
                    _ => None,
                };
                if let Some((nn, expected_arity)) = nif_spec {
                    if args.len() == expected_arity {
                        let arr = self
                            .b
                            .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                        for a in args {
                            let av = self.lower_expr(a)?;
                            let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, av);
                        }
                        let nsym = self.emit_sym_str(nn);
                        return Ok(self.b.call_helper(ACTOR_HELPER_NIF_CALL_SYNC, nsym, arr));
                    }
                }
            }
            if let Some(sig) = self
                .layout
                .class_sigs
                .get(&(cls.clone(), format!("self.{method}")))
                .cloned()
            {
                let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
                    || kw_args.iter().any(|(k, v)| k == "**" || matches!(v, Expr::DoubleSplat(_)));
                let blk_v = self.eval_block_opt(block, block_arg)?;
                let cls_sym_v = self.emit_sym_imm(cls);
                if has_splat {
                    let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
                    return self.call_sig_slot_splat(&sig, Some(cls_sym_v), pos_arr, kw_map, blk_v);
                }
                let mut arg_regs = Vec::with_capacity(args.len());
                for a in args {
                    arg_regs.push(self.lower_expr(a)?);
                }
                let mut kw_regs = Vec::with_capacity(kw_args.len());
                for (k, v) in kw_args {
                    kw_regs.push((k.clone(), self.lower_expr(v)?));
                }
                return self.call_sig_slot(
                    &format!("{cls}.self.{method}"),
                    &sig,
                    Some(cls_sym_v),
                    &arg_regs,
                    &kw_regs,
                    blk_v,
                );
            }
            if method == "respond_to?"
                && args.len() == 1
                && block.is_none()
                && block_arg.is_none()
                && kw_args.is_empty()
            {
                if let Expr::Sym(m) | Expr::Str(m) = &args[0] {
                    let is_universal = matches!(
                        m.as_str(),
                        "nil?"
                            | "to_s"
                            | "class"
                            | "is_a?"
                            | "kind_of?"
                            | "instance_of?"
                            | "respond_to?"
                    );
                    let has = is_universal
                        || self
                            .layout
                            .class_sigs
                            .contains_key(&(cls.clone(), format!("self.{m}")))
                        || (m == "new" && self.layout.class_ancestors.contains_key(cls));
                    return Ok(if has { self.v_true } else { self.v_false });
                }
                let mv = self.lower_expr(&args[0])?;
                let out = self.b.new_vreg();
                self.b.mov(out, self.v_false);
                let l_yes = self.b.new_label();
                let l_done = self.b.new_label();
                let mut methods: Vec<&str> = vec![
                    "nil?",
                    "to_s",
                    "class",
                    "is_a?",
                    "kind_of?",
                    "instance_of?",
                    "respond_to?",
                ];
                if self.layout.class_ancestors.contains_key(cls) {
                    methods.push("new");
                }
                for (c, m) in self.layout.class_sigs.keys() {
                    if c == cls {
                        if let Some(stripped) = m.strip_prefix("self.") {
                            if !methods.contains(&stripped) {
                                methods.push(stripped);
                            }
                        }
                    }
                }
                for m in methods {
                    let l_try_str = self.b.new_label();
                    let l_next = self.b.new_label();
                    let ms = self.emit_sym_imm(m);
                    self.b.branch_eq(mv, ms, l_yes, l_try_str);
                    self.b.bind_label(l_try_str);
                    let s = self.emit_sym_str(m);
                    let eq = self.b.call_helper(ACTOR_HELPER_VAL_EQ, mv, s);
                    self.b.branch_eq(eq, self.v_true, l_yes, l_next);
                    self.b.bind_label(l_next);
                }
                self.b.jump(l_done);
                self.b.bind_label(l_yes);
                self.b.mov(out, self.v_true);
                self.b.bind_label(l_done);
                return Ok(out);
            }
        }

        if self.in_class_method && matches!(receiver, Expr::SelfRef) {
            if let Some(cls) = self.current_class.clone() {
                if method == "new" && block.is_none() && block_arg.is_none() {
                    return self.lower_new_object(&cls, args, kw_args);
                }
                if let Some(sig) = self
                    .layout
                    .class_sigs
                    .get(&(cls.clone(), format!("self.{method}")))
                    .cloned()
                {
                    let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
                        || kw_args.iter().any(|(k, v)| k == "**" || matches!(v, Expr::DoubleSplat(_)));
                    let blk_v = self.eval_block_opt(block, block_arg)?;
                    let self_v = *self
                        .locals
                        .get("self")
                        .ok_or_else(|| RubyFrontendError::new("missing self"))?;
                    if has_splat {
                        let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
                        return self.call_sig_slot_splat(&sig, Some(self_v), pos_arr, kw_map, blk_v);
                    }
                    let mut arg_regs = Vec::with_capacity(args.len());
                    for a in args {
                        arg_regs.push(self.lower_expr(a)?);
                    }
                    let mut kw_regs = Vec::with_capacity(kw_args.len());
                    for (k, v) in kw_args {
                        kw_regs.push((k.clone(), self.lower_expr(v)?));
                    }
                    return self.call_sig_slot(
                        &format!("{cls}.self.{method}"),
                        &sig,
                        Some(self_v),
                        &arg_regs,
                        &kw_regs,
                        blk_v,
                    );
                }
            }
        }

        let recv_class = self.infer_expr_class(receiver);
        let rv = self.lower_expr(receiver)?;
        self.lower_method_call_on_vreg(recv_class, rv, method, args, kw_args, block, block_arg)
    }

    pub(super) fn lower_method_call_on_vreg(
        &mut self,
        recv_class: Option<String>,
        rv: VReg,
        method: &str,
        args: &[Expr],
        kw_args: &[(String, Expr)],
        block: Option<&Block>,
        block_arg: Option<&Expr>,
    ) -> Result<VReg, RubyFrontendError> {
        if method == "__send__" {
            return self.lower_send_dynamic(rv, args, kw_args, block, block_arg);
        }
        if method == "downto" && kw_args.is_empty() && args.len() == 1 && block.is_some() {
            return self.lower_downto_block(rv, &args[0], block.unwrap());
        }
        let is_enum = matches!(
            method,
            "each"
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
        );
        let recv_overrides_method = recv_class.as_ref().is_some_and(|cls| {
            self.layout
                .class_sigs
                .contains_key(&(cls.clone(), method.to_string()))
        });
        if is_enum
            && kw_args.is_empty()
            && !recv_overrides_method
            && (block.is_some() || block_arg.is_some())
        {
            let valid_arity = if matches!(method, "reduce" | "inject") {
                args.len() <= 1
            } else {
                args.is_empty()
            };
            if !valid_arity {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments ({}) for '.{method}'",
                    args.len()
                )));
            }
            let poly_override =
                recv_class.is_none() && self.layout.method_dispatch.contains_key(method);
            if poly_override {
                let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, rv, self.zero);
                let obj_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_OBJECT).0);
                let l_obj = self.b.new_label();
                let l_builtin = self.b.new_label();
                let l_done = self.b.new_label();
                let out = self.b.new_vreg();
                self.b.branch_eq(tv, obj_tag, l_obj, l_builtin);

                self.b.bind_label(l_obj);
                let mut arg_regs = Vec::with_capacity(args.len());
                for a in args {
                    arg_regs.push(self.lower_expr(a)?);
                }
                let blk_v = self.eval_block_opt(block, block_arg)?;
                let obj_r = self.dispatch_user_method(None, rv, method, &arg_regs, &[], blk_v)?;
                self.b.mov(out, obj_r);
                self.b.jump(l_done);

                self.b.bind_label(l_builtin);
                let br = if let Some(blk) = block {
                    if should_inline_iter_block(method, args, kw_args, blk, block_arg) {
                        self.lower_iterator_block(rv, method, blk)?
                    } else {
                        let bv = self.eval_block_opt(block, block_arg)?.unwrap();
                        self.lower_closure_enumerable(rv, method, args, bv)?
                    }
                } else {
                    let bv = self.eval_block_opt(block, block_arg)?.unwrap();
                    self.lower_closure_enumerable(rv, method, args, bv)?
                };
                self.b.mov(out, br);
                self.b.jump(l_done);
                self.b.bind_label(l_done);
                return Ok(out);
            }
            if let Some(blk) = block {
                if should_inline_iter_block(method, args, kw_args, blk, block_arg) {
                    return self.lower_iterator_block(rv, method, blk);
                }
            }
            let blk_v = self.eval_block_opt(block, block_arg)?.unwrap();
            return self.lower_closure_enumerable(rv, method, args, blk_v);
        }

        if method == "call"
            && block.is_none()
            && block_arg.is_none()
            && !recv_overrides_method
            && (kw_args.is_empty()
                || recv_class.as_deref() == Some("Proc")
                || !self.layout.method_dispatch.contains_key("call"))
        {
            let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
                || !kw_args.is_empty();
            if has_splat {
                let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
                if let Some(km) = kw_map {
                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, pos_arr, km);
                }
                let argc_v = self
                    .b
                    .call_helper(ACTOR_HELPER_PUSH_ARGS_ARRAY, pos_arr, self.zero);
                let res = self
                    .b
                    .call_helper(ACTOR_HELPER_CLOSURE_CALL, rv, argc_v);
                self.emit_unwind_check();
                return Ok(res);
            }
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(self.lower_expr(a)?);
            }
            return Ok(self.call_closure_vreg(rv, &arg_regs));
        }

        if block.is_none() && block_arg.is_none() && kw_args.is_empty() && !recv_overrides_method {
            let is_builtin_candidate = match method {
                "nil?" | "to_s" | "inspect" | "freeze" | "length" | "size" | "strip" | "to_i"
                | "to_f" | "keys" | "values" | "clear" | "empty?" | "to_a" | "first" | "begin"
                | "last" | "end" | "exclude_end?" | "min" | "max" | "class" | "source" => {
                    args.is_empty()
                }
                "push" | "include?" | "cover?" | "start_with?" | "end_with?" | "delete"
                | "has_key?" | "key?" | "is_a?" | "kind_of?" | "instance_of?" | "respond_to?"
                | "match" | "match?" | "scan" => args.len() == 1,
                "split" | "join" => args.len() <= 1,
                "ljust" => (1..=2).contains(&args.len()),
                "gsub" | "sub" => args.len() == 2,
                _ => false,
            };

            if is_builtin_candidate {
                let poly_override =
                    recv_class.is_none() && self.layout.method_dispatch.contains_key(method);
                if poly_override {
                    let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, rv, self.zero);
                    let obj_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_OBJECT).0);
                    let l_obj = self.b.new_label();
                    let l_builtin = self.b.new_label();
                    let l_done = self.b.new_label();
                    let out = self.b.new_vreg();
                    self.b.branch_eq(tv, obj_tag, l_obj, l_builtin);

                    self.b.bind_label(l_obj);
                    let mut arg_regs = Vec::with_capacity(args.len());
                    for a in args {
                        arg_regs.push(self.lower_expr(a)?);
                    }
                    let obj_r =
                        self.dispatch_user_method(None, rv, method, &arg_regs, &[], None)?;
                    self.b.mov(out, obj_r);
                    self.b.jump(l_done);

                    self.b.bind_label(l_builtin);
                    let br = self.lower_builtin_method(recv_class.as_deref(), rv, method, args)?;
                    self.b.mov(out, br);
                    self.b.jump(l_done);
                    self.b.bind_label(l_done);
                    return Ok(out);
                }
                return self.lower_builtin_method(recv_class.as_deref(), rv, method, args);
            }
        }

        let has_splat = args.iter().any(|a| matches!(a, Expr::Splat(_)))
            || kw_args
                .iter()
                .any(|(k, v)| k == "**" || matches!(v, Expr::DoubleSplat(_)));
        if has_splat {
            let (pos_arr, kw_map) = self.lower_args_with_splats(args, kw_args)?;
            let blk_v = self.eval_block_opt(block, block_arg)?;
            if let Some(cls) = recv_class {
                let sig = self
                    .layout
                    .class_sigs
                    .get(&(cls.clone(), method.to_string()))
                    .cloned()
                    .ok_or_else(|| {
                        RubyFrontendError::new(format!("undefined method '.{method}' on {cls}"))
                    })?;
                return self.call_sig_slot_splat(&sig, Some(rv), pos_arr, kw_map, blk_v);
            }
            let candidates = self
                .layout
                .method_dispatch
                .get(method)
                .cloned()
                .ok_or_else(|| {
                    RubyFrontendError::new(format!(
                        "cannot resolve method '.{method}' on receiver"
                    ))
                })?;
            if candidates.len() == 1 {
                return self.call_sig_slot_splat(&candidates[0].1, Some(rv), pos_arr, kw_map, blk_v);
            }
            let cls_sym = self.b.call_helper(ACTOR_HELPER_RUBY_CLASS, rv, self.zero);
            let out = self.b.new_vreg();
            self.b.mov(out, self.nil);
            let l_done = self.b.new_label();
            for (cid, sig) in &candidates {
                let l_match = self.b.new_label();
                let l_next = self.b.new_label();
                let c_val = self.emit_sym_id_imm(*cid);
                self.b.branch_eq(cls_sym, c_val, l_match, l_next);
                self.b.bind_label(l_match);
                let r = self.call_sig_slot_splat(sig, Some(rv), pos_arr, kw_map, blk_v)?;
                self.b.mov(out, r);
                self.b.jump(l_done);
                self.b.bind_label(l_next);
            }
            let err_msg = self.emit_sym_str(&format!("NoMethodError: undefined method '{method}'"));
            let _ = self.b.call_helper(ACTOR_HELPER_RAISE, err_msg, self.zero);
            self.emit_unwind_check();
            self.b.jump(l_done);
            self.b.bind_label(l_done);
            return Ok(out);
        }

        let mut arg_regs = Vec::with_capacity(args.len());
        for a in args {
            arg_regs.push(self.lower_expr(a)?);
        }
        let mut kw_regs = Vec::with_capacity(kw_args.len());
        for (k, v) in kw_args {
            kw_regs.push((k.clone(), self.lower_expr(v)?));
        }
        let blk_v = self.eval_block_opt(block, block_arg)?;
        self.dispatch_user_method(recv_class, rv, method, &arg_regs, &kw_regs, blk_v)
    }

    fn lower_builtin_method(
        &mut self,
        recv_class: Option<&str>,
        rv: VReg,
        method: &str,
        args: &[Expr],
    ) -> Result<VReg, RubyFrontendError> {
        match method {
            "nil?" if args.is_empty() => {
                Ok(self
                    .b
                    .select(SelectCond::Eq, rv, self.nil, self.v_true, self.v_false))
            }
            "to_s" | "inspect" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_TO_STR, rv, self.zero))
            }
            "freeze" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_STR_FREEZE, rv, self.zero))
            }
            "length" | "size" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_LEN, rv, self.zero))
            }
            "push" if args.len() == 1 => {
                let av = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_PUSH, rv, av))
            }
            "include?" | "cover?" if args.len() == 1 => {
                let item = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_INCLUDE, rv, item))
            }
            "to_a" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_RANGE_TO_A, rv, self.zero))
            }
            "first" | "begin" if args.is_empty() => {
                Ok(self
                    .b
                    .call_helper(ACTOR_HELPER_RANGE_BOUNDS, rv, self.one_raw))
            }
            "last" | "end" if args.is_empty() => {
                let k = self.b.const_i64(RedValue::from_int(1).0);
                Ok(self.b.call_helper(ACTOR_HELPER_RANGE_BOUNDS, rv, k))
            }
            "exclude_end?" if args.is_empty() => {
                let k = self.b.const_i64(RedValue::from_int(2).0);
                Ok(self.b.call_helper(ACTOR_HELPER_RANGE_BOUNDS, rv, k))
            }
            "min" if args.is_empty() => {
                let k = self.b.const_i64(RedValue::from_int(3).0);
                Ok(self.b.call_helper(ACTOR_HELPER_RANGE_BOUNDS, rv, k))
            }
            "max" if args.is_empty() => {
                let k = self.b.const_i64(RedValue::from_int(4).0);
                Ok(self.b.call_helper(ACTOR_HELPER_RANGE_BOUNDS, rv, k))
            }
            "class" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_RUBY_CLASS, rv, self.zero))
            }
            "is_a?" | "kind_of?" if args.len() == 1 => {
                if matches!(&args[0], Expr::Const(c) if c == "Object") {
                    return Ok(self.v_true);
                }
                let target = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_IS_A, rv, target))
            }
            "instance_of?" if args.len() == 1 => {
                let target = self.lower_expr(&args[0])?;
                let cls_sym = self.b.call_helper(ACTOR_HELPER_RUBY_CLASS, rv, self.zero);
                Ok(self
                    .b
                    .select(SelectCond::Eq, cls_sym, target, self.v_true, self.v_false))
            }
            "respond_to?" if args.len() == 1 => self.lower_respond_to(rv, recv_class, &args[0]),
            "split" if args.len() <= 1 => {
                let sep = if let Some(a) = args.first() {
                    self.lower_expr(a)?
                } else {
                    self.emit_sym_str(" ")
                };
                Ok(self.b.call_helper(ACTOR_HELPER_STR_SPLIT, rv, sep))
            }
            "strip" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_STR_STRIP, rv, self.zero))
            }
            "join" if args.len() <= 1 => {
                let sep = if let Some(a) = args.first() {
                    self.lower_expr(a)?
                } else {
                    self.emit_sym_str("")
                };
                Ok(self.b.call_helper(ACTOR_HELPER_ARR_JOIN, rv, sep))
            }
            "start_with?" if args.len() == 1 => {
                let prefix = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_STR_STARTS_WITH, rv, prefix))
            }
            "end_with?" if args.len() == 1 => {
                let suffix = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_STR_ENDS_WITH, rv, suffix))
            }
            "sub" if args.len() == 2 => {
                let from = self.lower_expr(&args[0])?;
                let to = self.lower_expr(&args[1])?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, to, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_SUB, rv, from))
            }
            "gsub" if args.len() == 2 => {
                let from = self.lower_expr(&args[0])?;
                let to = self.lower_expr(&args[1])?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, to, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_GSUB, rv, from))
            }
            "match" if args.len() == 1 => {
                let pat = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_MATCH, rv, pat))
            }
            "match?" if args.len() == 1 => {
                let pat = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_BOOL, rv, pat))
            }
            "scan" if args.len() == 1 => {
                let pat = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_SCAN, rv, pat))
            }
            "source" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_REGEX_SOURCE, rv, self.zero))
            }
            "to_i" if args.is_empty() => Ok(self.b.call_helper(ACTOR_HELPER_TO_I, rv, self.zero)),
            "to_f" if args.is_empty() => Ok(self.b.call_helper(ACTOR_HELPER_TO_F, rv, self.zero)),
            "keys" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_MAP_KEYS, rv, self.zero))
            }
            "values" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_MAP_VALUES, rv, self.zero))
            }
            "delete" if args.len() == 1 => {
                let key = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_MAP_DELETE, rv, key))
            }
            "has_key?" | "key?" if args.len() == 1 => {
                let key = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_HAS_KEY, rv, key))
            }
            "clear" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_MAP_CLEAR, rv, self.zero))
            }
            "ljust" if (1..=2).contains(&args.len()) => {
                let w = self.lower_expr(&args[0])?;
                let pad = if let Some(pa) = args.get(1) {
                    self.lower_expr(pa)?
                } else {
                    self.nil
                };
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, pad, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_STR_LJUST, rv, w))
            }
            "empty?" if args.is_empty() => {
                Ok(self.b.call_helper(ACTOR_HELPER_EMPTY, rv, self.zero))
            }
            _ => unreachable!("is_builtin_candidate mismatch for .{method}"),
        }
    }

    fn builtin_classes_supporting(method: &str) -> &'static [&'static str] {
        match method {
            "nil?" | "to_s" | "inspect" | "class" | "is_a?" | "kind_of?" | "instance_of?"
            | "respond_to?" => &[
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
                "Regexp",
                "Actor",
            ],
            "freeze" => &["String"],
            "length" | "size" | "empty?" => &["String", "Array", "Hash", "Range"],
            "push" => &["String", "Array"],
            "include?" => &["String", "Array", "Hash", "Range"],
            "cover?" | "begin" | "end" | "exclude_end?" | "min" | "max" => &["Range"],
            "to_a" | "first" | "last" => &["Array", "Range"],
            "split" | "strip" | "start_with?" | "end_with?" | "gsub" | "sub" | "scan" | "ljust" => {
                &["String"]
            }
            "match" | "match?" => &["String", "Regexp"],
            "source" => &["Regexp"],
            "join" => &["Array"],
            "to_i" | "to_f" => &["Integer", "Float", "String"],
            "times" | "downto" => &["Integer"],
            "keys" | "values" | "delete" | "clear" | "has_key?" | "key?" => &["Hash"],
            "call" => &["Proc"],
            "each" => &["Array", "Hash", "Range"],
            "map" | "select" | "reject" | "find" | "detect" | "any?" | "all?"
            | "each_with_index" | "reduce" | "inject" => &["Array", "Range"],
            _ => &[],
        }
    }

    fn lower_respond_to(
        &mut self,
        rv: VReg,
        recv_class: Option<&str>,
        arg: &Expr,
    ) -> Result<VReg, RubyFrontendError> {
        let is_universal = |m: &str| {
            matches!(
                m,
                "nil?"
                    | "to_s"
                    | "inspect"
                    | "class"
                    | "is_a?"
                    | "kind_of?"
                    | "instance_of?"
                    | "respond_to?"
            )
        };
        if let Expr::Sym(mname) | Expr::Str(mname) = arg {
            if is_universal(mname) {
                return Ok(self.v_true);
            }
            if let Some(cls) = recv_class {
                let has = self
                    .layout
                    .class_sigs
                    .contains_key(&(cls.to_string(), mname.clone()));
                return Ok(if has { self.v_true } else { self.v_false });
            }
            let mut matching_syms: Vec<u32> = Self::builtin_classes_supporting(mname)
                .iter()
                .map(|c| intern_symbol(c))
                .collect();
            if let Some(cands) = self.layout.method_dispatch.get(mname) {
                for (cid, _) in cands {
                    if !matching_syms.contains(cid) {
                        matching_syms.push(*cid);
                    }
                }
            }
            if matching_syms.is_empty() {
                return Ok(self.v_false);
            }
            let cls_sym = self.b.call_helper(ACTOR_HELPER_RUBY_CLASS, rv, self.zero);
            let out = self.b.new_vreg();
            self.b.mov(out, self.v_false);
            let l_yes = self.b.new_label();
            let l_done = self.b.new_label();
            for csym in matching_syms {
                let l_next = self.b.new_label();
                let cv = self.emit_sym_id_imm(csym);
                self.b.branch_eq(cls_sym, cv, l_yes, l_next);
                self.b.bind_label(l_next);
            }
            self.b.jump(l_done);
            self.b.bind_label(l_yes);
            self.b.mov(out, self.v_true);
            self.b.bind_label(l_done);
            return Ok(out);
        }

        let mv = self.lower_expr(arg)?;
        Ok(self.b.call_helper(ACTOR_HELPER_DYNAMIC_RESPOND_TO, rv, mv))
    }

    pub(super) fn dispatch_user_method(
        &mut self,
        recv_class: Option<String>,
        rv: VReg,
        method: &str,
        arg_regs: &[VReg],
        kw_regs: &[(String, VReg)],
        blk_v: Option<VReg>,
    ) -> Result<VReg, RubyFrontendError> {
        if let Some(cls) = recv_class {
            let sig = self
                .layout
                .class_sigs
                .get(&(cls.clone(), method.to_string()))
                .ok_or_else(|| {
                    RubyFrontendError::new(format!("undefined method '.{method}' on {cls}"))
                })?;
            return self.call_sig_slot(
                &format!("{cls}#{method}"),
                sig,
                Some(rv),
                arg_regs,
                kw_regs,
                blk_v,
            );
        }

        let Some(candidates) = self.layout.method_dispatch.get(method) else {
            return Err(RubyFrontendError::new(format!(
                "cannot resolve method '.{method}' on receiver"
            )));
        };

        let kw_names: Vec<&str> = kw_regs.iter().map(|(k, _)| k.as_str()).collect();
        let compat: Vec<&(u32, FnSig)> = candidates
            .iter()
            .filter(|(_, s)| s.accepts_call(arg_regs.len(), &kw_names))
            .collect();

        if compat.is_empty() {
            return Err(RubyFrontendError::new(format!(
                "wrong number of arguments or invalid keywords ({} pos, {} kw) for method '.{method}'",
                arg_regs.len(),
                kw_regs.len()
            )));
        }

        if compat.len() == 1 && candidates.len() == 1 {
            return self.call_sig_slot(
                &format!(".{method}"),
                &compat[0].1,
                Some(rv),
                arg_regs,
                kw_regs,
                blk_v,
            );
        }

        let cls_sym = self.b.call_helper(ACTOR_HELPER_RUBY_CLASS, rv, self.zero);
        let out = self.b.new_vreg();
        self.b.mov(out, self.nil);
        let l_done = self.b.new_label();

        for (cid, sig) in &compat {
            let l_match = self.b.new_label();
            let l_next = self.b.new_label();
            let c_val = self.emit_sym_id_imm(*cid);
            self.b.branch_eq(cls_sym, c_val, l_match, l_next);
            self.b.bind_label(l_match);
            let r = self.call_sig_slot(
                &format!(".{method}"),
                sig,
                Some(rv),
                arg_regs,
                kw_regs,
                blk_v,
            )?;
            self.b.mov(out, r);
            self.b.jump(l_done);
            self.b.bind_label(l_next);
        }

        let err_msg = self.emit_sym_str(&format!("NoMethodError: undefined method '{method}'"));
        let _ = self.b.call_helper(ACTOR_HELPER_RAISE, err_msg, self.zero);
        self.emit_unwind_check();
        self.b.jump(l_done);
        self.b.bind_label(l_done);
        Ok(out)
    }

}
