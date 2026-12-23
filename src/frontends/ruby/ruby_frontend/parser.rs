use super::ast::{
    AssignTarget, BinOp, Block, ClassDef, Expr, FnDef, KwParamSpec, ModuleDef, ParamSpec, Program,
    Stmt, UnaryOp, is_class_method_name,
};
use super::lexer::{RubyFrontendError, Token, TokenKind};

pub(super) struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    in_block_params: bool,
}

impl Parser {
    pub(super) fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            in_block_params: false,
        }
    }

    fn cur(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn peek(&self, offset: usize) -> &TokenKind {
        self.tokens
            .get(self.pos + offset)
            .map(|t| &t.kind)
            .unwrap_or(&TokenKind::Eof)
    }

    fn advance(&mut self) -> Token {
        let tok = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn skip_newlines(&mut self) {
        while matches!(self.cur().kind, TokenKind::Newline) {
            self.pos += 1;
        }
    }

    fn expect_stmt_end(&mut self) -> Result<(), RubyFrontendError> {
        match self.cur().kind {
            TokenKind::Newline
            | TokenKind::Eof
            | TokenKind::KwEnd
            | TokenKind::KwElse
            | TokenKind::KwElsif
            | TokenKind::KwWhen
            | TokenKind::KwRescue
            | TokenKind::KwEnsure
            | TokenKind::RBrace => {
                if matches!(self.cur().kind, TokenKind::Newline) {
                    self.pos += 1;
                }
                Ok(())
            }
            _ => Err(RubyFrontendError::new(format!(
                "line {}: unexpected token {:?} at end of statement",
                self.cur().line,
                self.cur().kind
            ))),
        }
    }

    pub(super) fn parse_program(&mut self) -> Result<Program, RubyFrontendError> {
        let mut modules = Vec::new();
        let mut classes = Vec::new();
        let mut functions = Vec::new();
        let mut constants = Vec::new();
        let mut top_level = Vec::new();

        loop {
            self.skip_newlines();
            match &self.cur().kind {
                TokenKind::Eof => break,
                TokenKind::KwModule => {
                    self.parse_module_into("", &mut modules, &mut classes, &mut functions)?
                }
                TokenKind::KwClass => classes.push(self.parse_class_with_prefix("")?),
                TokenKind::KwDef => functions.push(self.parse_def()?),
                TokenKind::Const(cname) if matches!(self.peek(1), TokenKind::Eq) => {
                    let cname = cname.clone();
                    self.advance();
                    self.advance();
                    let val = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    constants.push((cname, val));
                }
                _ => top_level.push(self.parse_stmt()?),
            }
        }

        Ok(Program {
            modules,
            classes,
            functions,
            constants,
            top_level,
        })
    }

    fn parse_attr_macro(
        &mut self,
        mode: &str,
        methods: &mut Vec<FnDef>,
    ) -> Result<(), RubyFrontendError> {
        let line = self.cur().line;
        self.advance(); // attr_accessor | attr_reader | attr_writer
        let has_paren = if matches!(self.cur().kind, TokenKind::LParen) {
            self.advance();
            true
        } else {
            false
        };
        let mut names = Vec::new();
        loop {
            match self.advance().kind {
                TokenKind::Sym(s) | TokenKind::Ident(s) => names.push(s),
                other => {
                    return Err(RubyFrontendError::new(format!(
                        "line {line}: expected attribute symbol after {mode}, got {other:?}"
                    )))
                }
            }
            if matches!(self.cur().kind, TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        if has_paren {
            if !matches!(self.cur().kind, TokenKind::RParen) {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected ')' closing {mode}"
                )));
            }
            self.advance();
        }
        self.expect_stmt_end()?;

        let need_reader = mode == "attr_accessor" || mode == "attr_reader";
        let need_writer = mode == "attr_accessor" || mode == "attr_writer";
        for attr in names {
            let ivar = format!("@{attr}");
            if need_reader {
                methods.push(FnDef {
                    name: attr.clone(),
                    params: Vec::new(),
                    rest_param: None,
                    kw_params: Vec::new(),
                    kw_rest_param: None,
                    block_param: None,
                    body: vec![Stmt::Expr(Expr::Ivar(ivar.clone()))],
                    super_target: None,
                    def_line: line,
                });
            }
            if need_writer {
                methods.push(FnDef {
                    name: format!("{attr}="),
                    params: vec![ParamSpec {
                        name: "val".to_string(),
                        default: None,
                    }],
                    rest_param: None,
                    kw_params: Vec::new(),
                    kw_rest_param: None,
                    block_param: None,
                    body: vec![Stmt::IvarAssign {
                        name: ivar,
                        value: Expr::Var("val".to_string()),
                    }],
                    super_target: None,
                    def_line: line,
                });
            }
        }
        Ok(())
    }

    fn parse_qualified_const(&mut self) -> Result<String, RubyFrontendError> {
        let line = self.cur().line;
        if matches!(self.cur().kind, TokenKind::ColonColon) {
            self.advance();
        }
        let mut name = match self.advance().kind {
            TokenKind::Const(c) => c,
            other => {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected constant name, got {other:?}"
                )))
            }
        };
        while matches!(self.cur().kind, TokenKind::ColonColon) {
            self.advance();
            match self.advance().kind {
                TokenKind::Const(part) => {
                    name.push_str("::");
                    name.push_str(&part);
                }
                other => {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: expected constant name after '::', got {other:?}",
                        self.cur().line
                    )))
                }
            }
        }
        Ok(name)
    }

    fn qualify_name(prefix: &str, name: &str) -> String {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}::{name}")
        }
    }

    fn parse_module_into(
        &mut self,
        prefix: &str,
        modules: &mut Vec<ModuleDef>,
        classes: &mut Vec<ClassDef>,
        _functions: &mut Vec<FnDef>,
    ) -> Result<(), RubyFrontendError> {
        let _line = self.cur().line;
        self.advance(); // module
        let raw_name = self.parse_qualified_const()?;
        let full_name = Self::qualify_name(prefix, &raw_name);
        self.skip_newlines();
        let mut constants = Vec::new();
        let mut methods: Vec<FnDef> = Vec::new();
        let mut module_function_mode = false;
        loop {
            self.skip_newlines();
            match &self.cur().kind {
                TokenKind::KwEnd => {
                    self.advance();
                    break;
                }
                TokenKind::KwModule => {
                    self.parse_module_into(&full_name, modules, classes, _functions)?;
                }
                TokenKind::KwClass => {
                    classes.push(self.parse_class_with_prefix(&full_name)?);
                }
                TokenKind::KwDef => {
                    let m = self.parse_def()?;
                    if module_function_mode && !is_class_method_name(&m.name) {
                        let sname = format!("self.{}", m.name);
                        if !methods.iter().any(|existing| existing.name == sname) {
                            let mut sm = m.clone();
                            sm.name = sname;
                            methods.push(sm);
                        }
                    }
                    methods.push(m);
                }
                TokenKind::Const(cname) if matches!(self.peek(1), TokenKind::Eq) => {
                    let cname = cname.clone();
                    self.advance();
                    self.advance();
                    let val = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    constants.push((format!("{full_name}::{cname}"), val));
                }
                TokenKind::Ident(m) if m == "module_function" => {
                    self.advance();
                    let has_paren = matches!(self.cur().kind, TokenKind::LParen);
                    if has_paren {
                        self.advance();
                    }
                    if has_paren || matches!(self.cur().kind, TokenKind::Sym(_)) {
                        while !matches!(
                            self.cur().kind,
                            TokenKind::Newline | TokenKind::Eof | TokenKind::KwEnd | TokenKind::RParen
                        ) {
                            match self.advance().kind {
                                TokenKind::Sym(sym_name) => {
                                    let sname = format!("self.{sym_name}");
                                    if !methods.iter().any(|existing| existing.name == sname) {
                                        if let Some(orig) = methods
                                            .iter()
                                            .find(|existing| existing.name == sym_name)
                                            .cloned()
                                        {
                                            let mut sm = orig;
                                            sm.name = sname;
                                            methods.push(sm);
                                        }
                                    }
                                }
                                TokenKind::Comma => {}
                                other => {
                                    return Err(RubyFrontendError::new(format!(
                                        "line {}: expected symbol in module_function, got {other:?}",
                                        self.cur().line
                                    )))
                                }
                            }
                        }
                        if has_paren && matches!(self.cur().kind, TokenKind::RParen) {
                            self.advance();
                        }
                        self.expect_stmt_end()?;
                    } else {
                        module_function_mode = true;
                        self.expect_stmt_end()?;
                    }
                }
                TokenKind::Ident(m) if matches!(m.as_str(), "private" | "public" | "protected") => {
                    self.advance();
                    while matches!(self.cur().kind, TokenKind::Sym(_) | TokenKind::Comma) {
                        self.advance();
                    }
                    self.expect_stmt_end()?;
                }
                TokenKind::Ident(m)
                    if matches!(m.as_str(), "attr_accessor" | "attr_reader" | "attr_writer") =>
                {
                    let mode = m.clone();
                    self.parse_attr_macro(&mode, &mut methods)?;
                }
                other => {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: expected method def, nested module/class, or end inside module {full_name}, got {other:?}",
                        self.cur().line
                    )))
                }
            }
        }
        if !methods.is_empty() || !constants.is_empty() {
            modules.push(ModuleDef {
                name: full_name,
                constants,
                methods,
            });
        }
        Ok(())
    }

    fn parse_class_with_prefix(&mut self, prefix: &str) -> Result<ClassDef, RubyFrontendError> {
        let _line = self.cur().line;
        self.advance(); // class
        let raw_name = self.parse_qualified_const()?;
        let name = Self::qualify_name(prefix, &raw_name);
        let parent = if matches!(self.cur().kind, TokenKind::Lt) {
            self.advance();
            Some(self.parse_qualified_const()?)
        } else {
            None
        };
        self.skip_newlines();
        let mut includes = Vec::new();
        let mut constants = Vec::new();
        let mut methods = Vec::new();
        loop {
            self.skip_newlines();
            match &self.cur().kind {
                TokenKind::KwEnd => {
                    self.advance();
                    break;
                }
                TokenKind::KwInclude => {
                    self.advance();
                    let mod_name = self.parse_qualified_const()?;
                    includes.push(mod_name);
                    self.expect_stmt_end()?;
                }
                TokenKind::Const(cname) if matches!(self.peek(1), TokenKind::Eq) => {
                    let cname = cname.clone();
                    self.advance();
                    self.advance();
                    let val = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    constants.push((format!("{name}::{cname}"), val));
                }
                TokenKind::Ident(m) if matches!(m.as_str(), "private" | "public" | "protected") => {
                    self.advance();
                    while matches!(self.cur().kind, TokenKind::Sym(_) | TokenKind::Comma) {
                        self.advance();
                    }
                    self.expect_stmt_end()?;
                }
                TokenKind::Ident(m)
                    if matches!(m.as_str(), "attr_accessor" | "attr_reader" | "attr_writer") =>
                {
                    let mode = m.clone();
                    self.parse_attr_macro(&mode, &mut methods)?;
                }
                TokenKind::KwDef => methods.push(self.parse_def()?),
                other => {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: expected method def or end inside class {name}, got {other:?}",
                        self.cur().line
                    )))
                }
            }
        }
        Ok(ClassDef {
            name,
            parent,
            includes,
            constants,
            methods,
        })
    }

    fn parse_def(&mut self) -> Result<FnDef, RubyFrontendError> {
        let line = self.cur().line;
        self.advance();
        let is_singleton = if matches!(self.cur().kind, TokenKind::KwSelf)
            && matches!(self.peek(1), TokenKind::Dot)
        {
            self.advance();
            self.advance();
            true
        } else {
            false
        };
        let mut raw_name = match self.advance().kind {
            TokenKind::Ident(s) => s,
            other => match other.keyword_str() {
                Some(kw) => kw.to_string(),
                None => {
                    return Err(RubyFrontendError::new(format!(
                        "line {line}: expected method name after def, got {other:?}"
                    )))
                }
            },
        };
        if matches!(self.cur().kind, TokenKind::Eq) {
            self.advance();
            raw_name.push('=');
        }
        let name = if is_singleton {
            format!("self.{raw_name}")
        } else {
            raw_name
        };
        let mut params = Vec::new();
        let mut rest_param: Option<String> = None;
        let mut kw_params = Vec::new();
        let mut kw_rest_param: Option<String> = None;
        let mut block_param: Option<String> = None;
        let mut seen_default = false;
        let mut seen_kw = false;
        let parse_param_list = |this: &mut Self,
                                params: &mut Vec<ParamSpec>,
                                rest_param: &mut Option<String>,
                                kw_params: &mut Vec<KwParamSpec>,
                                kw_rest_param: &mut Option<String>,
                                block_param: &mut Option<String>,
                                seen_default: &mut bool,
                                seen_kw: &mut bool|
         -> Result<(), RubyFrontendError> {
            loop {
                if matches!(this.cur().kind, TokenKind::Amp) {
                    this.advance();
                    let bname = match this.advance().kind {
                        TokenKind::Ident(p) => p,
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: expected block param name after '&', got {other:?}"
                            )))
                        }
                    };
                    *block_param = Some(bname);
                    break;
                }
                if matches!(this.cur().kind, TokenKind::StarStar) {
                    this.advance();
                    if kw_rest_param.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: duplicate **kwargs parameter"
                        )));
                    }
                    let kname = match this.advance().kind {
                        TokenKind::Ident(p) => p,
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: expected kwrest param name after '**', got {other:?}"
                            )))
                        }
                    };
                    *kw_rest_param = Some(kname);
                    *seen_kw = true;
                    if matches!(this.cur().kind, TokenKind::Comma) {
                        this.advance();
                        continue;
                    } else {
                        break;
                    }
                }
                if matches!(this.cur().kind, TokenKind::Star) {
                    this.advance();
                    if rest_param.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: duplicate *rest parameter"
                        )));
                    }
                    if *seen_kw {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: *rest parameter cannot follow keyword parameters"
                        )));
                    }
                    let rname = match this.advance().kind {
                        TokenKind::Ident(p) => p,
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: expected rest param name after '*', got {other:?}"
                            )))
                        }
                    };
                    *rest_param = Some(rname);
                    if matches!(this.cur().kind, TokenKind::Comma) {
                        this.advance();
                        continue;
                    } else {
                        break;
                    }
                }
                let pname = match this.advance().kind {
                    TokenKind::Ident(p) => p,
                    other => {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: expected param name, got {other:?}"
                        )))
                    }
                };
                if matches!(this.cur().kind, TokenKind::Colon) {
                    this.advance();
                    *seen_kw = true;
                    let default = if matches!(
                        this.cur().kind,
                        TokenKind::Comma
                            | TokenKind::RParen
                            | TokenKind::Amp
                            | TokenKind::Newline
                            | TokenKind::Eof
                    ) {
                        None
                    } else {
                        Some(this.parse_expr()?)
                    };
                    kw_params.push(KwParamSpec {
                        name: pname,
                        default,
                    });
                } else {
                    if *seen_kw {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: positional parameter '{pname}' cannot follow keyword parameter"
                        )));
                    }
                    if rest_param.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: positional parameter '{pname}' cannot follow *rest parameter"
                        )));
                    }
                    let default = if matches!(this.cur().kind, TokenKind::Eq) {
                        this.advance();
                        *seen_default = true;
                        Some(this.parse_expr()?)
                    } else {
                        if *seen_default {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: required parameter '{pname}' cannot follow optional parameter"
                            )));
                        }
                        None
                    };
                    params.push(ParamSpec {
                        name: pname,
                        default,
                    });
                }
                if matches!(this.cur().kind, TokenKind::Comma) {
                    this.advance();
                } else {
                    break;
                }
            }
            Ok(())
        };
        if matches!(self.cur().kind, TokenKind::LParen) {
            self.advance();
            if !matches!(self.cur().kind, TokenKind::RParen) {
                parse_param_list(
                    self,
                    &mut params,
                    &mut rest_param,
                    &mut kw_params,
                    &mut kw_rest_param,
                    &mut block_param,
                    &mut seen_default,
                    &mut seen_kw,
                )?;
            }
            if !matches!(self.cur().kind, TokenKind::RParen) {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected ')' after params"
                )));
            }
            self.advance();
        } else if matches!(
            self.cur().kind,
            TokenKind::Ident(_) | TokenKind::Star | TokenKind::StarStar | TokenKind::Amp
        ) {
            parse_param_list(
                self,
                &mut params,
                &mut rest_param,
                &mut kw_params,
                &mut kw_rest_param,
                &mut block_param,
                &mut seen_default,
                &mut seen_kw,
            )?;
        }
        self.skip_newlines();
        let body = self.parse_block(&[TokenKind::KwEnd])?;
        if !matches!(self.cur().kind, TokenKind::KwEnd) {
            return Err(RubyFrontendError::new(format!(
                "line {}: expected 'end' closing def {name}",
                self.cur().line
            )));
        }
        self.advance();
        Ok(FnDef {
            name,
            params,
            rest_param,
            kw_params,
            kw_rest_param,
            block_param,
            body,
            super_target: None,
            def_line: line,
        })
    }

    fn parse_block(&mut self, terminators: &[TokenKind]) -> Result<Vec<Stmt>, RubyFrontendError> {
        let mut stmts = Vec::new();
        loop {
            self.skip_newlines();
            if matches!(self.cur().kind, TokenKind::Eof)
                || terminators.iter().any(|t| *t == self.cur().kind)
            {
                break;
            }
            stmts.push(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    fn try_parse_multi_assign(&mut self) -> Result<Option<Stmt>, RubyFrontendError> {
        let saved = self.pos;
        let mut targets = Vec::new();
        let mut splat_count = 0usize;
        loop {
            let target = match self.cur().kind.clone() {
                TokenKind::Star => {
                    self.advance();
                    splat_count += 1;
                    match self.cur().kind.clone() {
                        TokenKind::Ident(n) => {
                            self.advance();
                            if n == "_" {
                                AssignTarget::SplatDiscard
                            } else {
                                AssignTarget::SplatLocal(n)
                            }
                        }
                        TokenKind::Ivar(n) => {
                            self.advance();
                            AssignTarget::SplatIvar(n)
                        }
                        _ => {
                            self.pos = saved;
                            return Ok(None);
                        }
                    }
                }
                TokenKind::Ident(n) => {
                    self.advance();
                    if n == "_" {
                        AssignTarget::Discard
                    } else {
                        AssignTarget::Local(n)
                    }
                }
                TokenKind::Ivar(n) => {
                    self.advance();
                    AssignTarget::Ivar(n)
                }
                _ => {
                    self.pos = saved;
                    return Ok(None);
                }
            };
            targets.push(target);
            if matches!(self.cur().kind, TokenKind::Comma) {
                self.advance();
                if matches!(self.cur().kind, TokenKind::Eq) {
                    break;
                }
            } else {
                break;
            }
        }
        if !matches!(self.cur().kind, TokenKind::Eq) || (targets.len() < 2 && splat_count == 0) {
            self.pos = saved;
            return Ok(None);
        }
        if splat_count > 1 {
            return Err(RubyFrontendError::new(format!(
                "line {}: multiple splat targets in multi-assignment",
                self.cur().line
            )));
        }
        self.advance(); // consume '='
        let mut values = Vec::new();
        loop {
            values.push(self.parse_expr()?);
            if matches!(self.cur().kind, TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        Ok(Some(Stmt::MultiAssign { targets, values }))
    }

    fn parse_stmt(&mut self) -> Result<Stmt, RubyFrontendError> {
        let stmt = if matches!(
            self.cur().kind,
            TokenKind::Ident(_) | TokenKind::Ivar(_) | TokenKind::Star
        ) {
            if let Some(ma) = self.try_parse_multi_assign()? {
                ma
            } else {
                self.parse_stmt_inner()?
            }
        } else {
            self.parse_stmt_inner()?
        };
        let stmt = if matches!(self.cur().kind, TokenKind::KwIf | TokenKind::KwUnless) {
            let is_unless = matches!(self.advance().kind, TokenKind::KwUnless);
            let raw_cond = self.parse_expr()?;
            let cond = if is_unless {
                Expr::Unary(UnaryOp::Not, Box::new(raw_cond))
            } else {
                raw_cond
            };
            Stmt::If {
                cond,
                then_body: vec![stmt],
                else_body: Vec::new(),
            }
        } else {
            stmt
        };
        self.expect_stmt_end()?;
        Ok(stmt)
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, RubyFrontendError> {
        let stmt = match &self.cur().kind {
            TokenKind::KwIf => self.parse_if(false)?,
            TokenKind::KwUnless => self.parse_if(true)?,
            TokenKind::KwWhile => self.parse_while()?,
            TokenKind::KwCase => Stmt::Expr(self.parse_case()?),
            TokenKind::KwBegin => Stmt::Expr(self.parse_begin()?),
            TokenKind::KwBreak => {
                self.advance();
                Stmt::Break
            }
            TokenKind::KwNext => {
                self.advance();
                Stmt::Next
            }
            TokenKind::KwRaise => {
                self.advance();
                let first = self.parse_expr()?;
                if matches!(self.cur().kind, TokenKind::Comma) {
                    self.advance();
                    let msg = self.parse_expr()?;
                    let combined = if let Expr::Const(cls) = first {
                        Expr::Binary(
                            BinOp::Add,
                            Box::new(Expr::Str(format!("{cls}: "))),
                            Box::new(Expr::MethodCall {
                                receiver: Box::new(msg),
                                method: "to_s".to_string(),
                                args: Vec::new(),
                                kw_args: Vec::new(),
                                block: None,
                                block_arg: None,
                            }),
                        )
                    } else {
                        msg
                    };
                    Stmt::Raise(combined)
                } else {
                    Stmt::Raise(first)
                }
            }
            TokenKind::KwReturn => {
                self.advance();
                if matches!(
                    self.cur().kind,
                    TokenKind::Newline
                        | TokenKind::Eof
                        | TokenKind::KwEnd
                        | TokenKind::KwElse
                        | TokenKind::KwElsif
                        | TokenKind::KwWhen
                        | TokenKind::KwRescue
                        | TokenKind::KwEnsure
                        | TokenKind::KwIf
                        | TokenKind::KwUnless
                        | TokenKind::RBrace
                ) {
                    Stmt::Return(None)
                } else {
                    Stmt::Return(Some(self.parse_expr()?))
                }
            }
            TokenKind::Ident(name) if matches!(self.peek(1), TokenKind::Eq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::Assign { name, value }
            }
            TokenKind::Ident(name)
                if matches!(
                    self.peek(1),
                    TokenKind::PlusEq
                        | TokenKind::MinusEq
                        | TokenKind::StarEq
                        | TokenKind::SlashEq
                        | TokenKind::PercentEq
                ) =>
            {
                let name = name.clone();
                self.advance();
                let op = match self.advance().kind {
                    TokenKind::PlusEq => BinOp::Add,
                    TokenKind::MinusEq => BinOp::Sub,
                    TokenKind::StarEq => BinOp::Mul,
                    TokenKind::SlashEq => BinOp::Div,
                    TokenKind::PercentEq => BinOp::Mod,
                    _ => unreachable!(),
                };
                let value = self.parse_expr()?;
                Stmt::CompoundAssign { name, op, value }
            }
            TokenKind::Ident(name) if matches!(self.peek(1), TokenKind::OrOrEq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::OrAssign { name, value }
            }
            TokenKind::Ident(name) if matches!(self.peek(1), TokenKind::AndAndEq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::AndAssign { name, value }
            }
            TokenKind::Ivar(name) if matches!(self.peek(1), TokenKind::Eq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::IvarAssign { name, value }
            }
            TokenKind::Ivar(name)
                if matches!(
                    self.peek(1),
                    TokenKind::PlusEq
                        | TokenKind::MinusEq
                        | TokenKind::StarEq
                        | TokenKind::SlashEq
                        | TokenKind::PercentEq
                ) =>
            {
                let name = name.clone();
                self.advance();
                let op = match self.advance().kind {
                    TokenKind::PlusEq => BinOp::Add,
                    TokenKind::MinusEq => BinOp::Sub,
                    TokenKind::StarEq => BinOp::Mul,
                    TokenKind::SlashEq => BinOp::Div,
                    TokenKind::PercentEq => BinOp::Mod,
                    _ => unreachable!(),
                };
                let value = self.parse_expr()?;
                Stmt::IvarCompoundAssign { name, op, value }
            }
            TokenKind::Ivar(name) if matches!(self.peek(1), TokenKind::OrOrEq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::IvarOrAssign { name, value }
            }
            TokenKind::Ivar(name) if matches!(self.peek(1), TokenKind::AndAndEq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::IvarAndAssign { name, value }
            }
            TokenKind::Ident(name)
                if name == "puts"
                    && matches!(
                        self.peek(1),
                        TokenKind::Str(_)
                            | TokenKind::Int(_)
                            | TokenKind::Float(_)
                            | TokenKind::Sym(_)
                            | TokenKind::Ident(_)
                            | TokenKind::Const(_)
                            | TokenKind::Ivar(_)
                            | TokenKind::KwTrue
                            | TokenKind::KwFalse
                            | TokenKind::KwNil
                            | TokenKind::KwSelf
                            | TokenKind::LBracket
                            | TokenKind::LBrace
                            | TokenKind::Bang
                    ) =>
            {
                self.advance(); // consume puts
                let mut args = Vec::new();
                loop {
                    args.push(self.parse_expr()?);
                    if matches!(self.cur().kind, TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                Stmt::Expr(Expr::Call {
                    name: "puts".to_string(),
                    args,
                    kw_args: Vec::new(),
                    block: None,
                    block_arg: None,
                })
            }
            _ => {
                let expr = self.parse_expr()?;
                if matches!(self.cur().kind, TokenKind::Eq) {
                    match expr {
                        Expr::Index(target, key) => {
                            self.advance();
                            let value = self.parse_expr()?;
                            Stmt::IndexAssign {
                                target: *target,
                                key: *key,
                                value,
                            }
                        }
                        Expr::MethodCall {
                            receiver,
                            method,
                            args,
                            kw_args,
                            block: None,
                            block_arg: None,
                        } if args.is_empty() && kw_args.is_empty() => {
                            self.advance();
                            let value = self.parse_expr()?;
                            Stmt::Expr(Expr::MethodCall {
                                receiver,
                                method: format!("{method}="),
                                args: vec![value],
                                kw_args: Vec::new(),
                                block: None,
                                block_arg: None,
                            })
                        }
                        _ => {
                            return Err(RubyFrontendError::new(format!(
                                "line {}: invalid assignment target",
                                self.cur().line
                            )));
                        }
                    }
                } else if matches!(self.cur().kind, TokenKind::OrOrEq | TokenKind::AndAndEq) {
                    let is_or = matches!(self.advance().kind, TokenKind::OrOrEq);
                    let value = self.parse_expr()?;
                    match expr {
                        Expr::Index(target, key) => {
                            if is_or {
                                Stmt::IndexOrAssign {
                                    target: *target,
                                    key: *key,
                                    value,
                                }
                            } else {
                                Stmt::IndexAndAssign {
                                    target: *target,
                                    key: *key,
                                    value,
                                }
                            }
                        }
                        Expr::MethodCall {
                            receiver,
                            method,
                            args,
                            kw_args,
                            block: None,
                            block_arg: None,
                        } if args.is_empty() && kw_args.is_empty() => {
                            if is_or {
                                Stmt::AttrOrAssign {
                                    receiver: *receiver,
                                    method,
                                    value,
                                }
                            } else {
                                Stmt::AttrAndAssign {
                                    receiver: *receiver,
                                    method,
                                    value,
                                }
                            }
                        }
                        _ => {
                            return Err(RubyFrontendError::new(format!(
                                "line {}: invalid conditional assignment target",
                                self.cur().line
                            )));
                        }
                    }
                } else {
                    Stmt::Expr(expr)
                }
            }
        };
        Ok(stmt)
    }

    fn parse_case(&mut self) -> Result<Expr, RubyFrontendError> {
        let line = self.cur().line;
        self.advance(); // case
        let subject = Box::new(self.parse_expr()?);
        self.skip_newlines();
        let mut whens = Vec::new();
        while matches!(self.cur().kind, TokenKind::KwWhen) {
            self.advance();
            let mut patterns = Vec::new();
            loop {
                patterns.push(self.parse_expr()?);
                if matches!(self.cur().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if matches!(self.cur().kind, TokenKind::KwThen) {
                self.advance();
            }
            self.skip_newlines();
            let body =
                self.parse_block(&[TokenKind::KwWhen, TokenKind::KwElse, TokenKind::KwEnd])?;
            whens.push((patterns, body));
        }
        let else_body = if matches!(self.cur().kind, TokenKind::KwElse) {
            self.advance();
            self.skip_newlines();
            self.parse_block(&[TokenKind::KwEnd])?
        } else {
            Vec::new()
        };
        if !matches!(self.cur().kind, TokenKind::KwEnd) {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected 'end' closing case"
            )));
        }
        self.advance();
        Ok(Expr::Case {
            subject,
            whens,
            else_body,
        })
    }

    fn parse_begin(&mut self) -> Result<Expr, RubyFrontendError> {
        let line = self.cur().line;
        self.advance(); // begin
        self.skip_newlines();
        let body =
            self.parse_block(&[TokenKind::KwRescue, TokenKind::KwEnsure, TokenKind::KwEnd])?;
        let mut rescue_var = None;
        let mut rescue_body = Vec::new();
        if matches!(self.cur().kind, TokenKind::KwRescue) {
            self.advance();
            if matches!(self.cur().kind, TokenKind::Const(_))
                && matches!(self.peek(1), TokenKind::FatArrow)
            {
                self.advance();
            }
            if matches!(self.cur().kind, TokenKind::FatArrow) {
                self.advance();
                match self.advance().kind {
                    TokenKind::Ident(v) => rescue_var = Some(v),
                    other => {
                        return Err(RubyFrontendError::new(format!(
                            "line {}: expected variable name after 'rescue =>', got {other:?}",
                            self.cur().line
                        )))
                    }
                }
            } else if let TokenKind::Ident(v) = &self.cur().kind {
                if matches!(
                    self.peek(1),
                    TokenKind::Newline | TokenKind::KwEnsure | TokenKind::KwEnd
                ) {
                    rescue_var = Some(v.clone());
                    self.advance();
                }
            }
            self.skip_newlines();
            rescue_body = self.parse_block(&[TokenKind::KwEnsure, TokenKind::KwEnd])?;
        }
        let ensure_body = if matches!(self.cur().kind, TokenKind::KwEnsure) {
            self.advance();
            self.skip_newlines();
            self.parse_block(&[TokenKind::KwEnd])?
        } else {
            Vec::new()
        };
        if !matches!(self.cur().kind, TokenKind::KwEnd) {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected 'end' closing begin"
            )));
        }
        self.advance();
        Ok(Expr::Begin {
            body,
            rescue_var,
            rescue_body,
            ensure_body,
        })
    }

    fn parse_if(&mut self, is_unless: bool) -> Result<Stmt, RubyFrontendError> {
        let line = self.cur().line;
        self.advance();
        let raw_cond = self.parse_expr()?;
        let cond = if is_unless {
            Expr::Unary(UnaryOp::Not, Box::new(raw_cond))
        } else {
            raw_cond
        };
        if matches!(self.cur().kind, TokenKind::KwThen) {
            self.advance();
        }
        self.skip_newlines();
        let then_body =
            self.parse_block(&[TokenKind::KwElsif, TokenKind::KwElse, TokenKind::KwEnd])?;
        let else_body = if matches!(self.cur().kind, TokenKind::KwElsif) {
            if is_unless {
                return Err(RubyFrontendError::new(format!(
                    "line {}: elsif not valid in unless",
                    self.cur().line
                )));
            }
            vec![self.parse_elsif_chain()?]
        } else if matches!(self.cur().kind, TokenKind::KwElse) {
            self.advance();
            self.skip_newlines();
            let body = self.parse_block(&[TokenKind::KwEnd])?;
            if !matches!(self.cur().kind, TokenKind::KwEnd) {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected 'end' closing if/else"
                )));
            }
            self.advance();
            body
        } else if matches!(self.cur().kind, TokenKind::KwEnd) {
            self.advance();
            Vec::new()
        } else {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected 'end' closing if"
            )));
        };

        Ok(Stmt::If {
            cond,
            then_body,
            else_body,
        })
    }

    fn parse_elsif_chain(&mut self) -> Result<Stmt, RubyFrontendError> {
        let line = self.cur().line;
        self.advance();
        let cond = self.parse_expr()?;
        if matches!(self.cur().kind, TokenKind::KwThen) {
            self.advance();
        }
        self.skip_newlines();
        let then_body =
            self.parse_block(&[TokenKind::KwElsif, TokenKind::KwElse, TokenKind::KwEnd])?;
        let else_body = if matches!(self.cur().kind, TokenKind::KwElsif) {
            vec![self.parse_elsif_chain()?]
        } else if matches!(self.cur().kind, TokenKind::KwElse) {
            self.advance();
            self.skip_newlines();
            let body = self.parse_block(&[TokenKind::KwEnd])?;
            if !matches!(self.cur().kind, TokenKind::KwEnd) {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected 'end' closing elsif/else"
                )));
            }
            self.advance();
            body
        } else if matches!(self.cur().kind, TokenKind::KwEnd) {
            self.advance();
            Vec::new()
        } else {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected 'end' closing elsif"
            )));
        };

        Ok(Stmt::If {
            cond,
            then_body,
            else_body,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, RubyFrontendError> {
        let line = self.cur().line;
        self.advance();
        let cond = self.parse_expr()?;
        self.skip_newlines();
        let body = self.parse_block(&[TokenKind::KwEnd])?;
        if !matches!(self.cur().kind, TokenKind::KwEnd) {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected 'end' closing while"
            )));
        }
        self.advance();
        Ok(Stmt::While { cond, body })
    }

    fn parse_expr(&mut self) -> Result<Expr, RubyFrontendError> {
        let expr = self.parse_ternary()?;
        if matches!(expr, Expr::Index(_, _))
            && matches!(
                self.cur().kind,
                TokenKind::PlusEq
                    | TokenKind::MinusEq
                    | TokenKind::StarEq
                    | TokenKind::SlashEq
                    | TokenKind::PercentEq
            )
        {
            let op = match self.advance().kind {
                TokenKind::PlusEq => BinOp::Add,
                TokenKind::MinusEq => BinOp::Sub,
                TokenKind::StarEq => BinOp::Mul,
                TokenKind::SlashEq => BinOp::Div,
                TokenKind::PercentEq => BinOp::Mod,
                _ => unreachable!(),
            };
            let value = self.parse_expr()?;
            let Expr::Index(target, key) = expr else {
                unreachable!()
            };
            return Ok(Expr::IndexCompoundAssign {
                target,
                key,
                op,
                value: Box::new(value),
            });
        }
        Ok(expr)
    }

    fn parse_ternary(&mut self) -> Result<Expr, RubyFrontendError> {
        let cond = self.parse_range()?;
        if matches!(self.cur().kind, TokenKind::Question) {
            let line = self.cur().line;
            self.advance();
            let then_expr = self.parse_expr()?;
            if !matches!(self.cur().kind, TokenKind::Colon) {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected ':' in ternary expression"
                )));
            }
            self.advance();
            let else_expr = self.parse_expr()?;
            return Ok(Expr::If {
                cond: Box::new(cond),
                then_body: vec![Stmt::Expr(then_expr)],
                else_body: vec![Stmt::Expr(else_expr)],
            });
        }
        Ok(cond)
    }

    fn parse_range(&mut self) -> Result<Expr, RubyFrontendError> {
        let start = self.parse_or()?;
        if matches!(self.cur().kind, TokenKind::DotDot | TokenKind::DotDotDot) {
            let exclusive = matches!(self.advance().kind, TokenKind::DotDotDot);
            let end = self.parse_or()?;
            return Ok(Expr::Range {
                start: Box::new(start),
                end: Box::new(end),
                exclusive,
            });
        }
        Ok(start)
    }

    fn parse_or(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_and()?;
        while matches!(self.cur().kind, TokenKind::OrOr | TokenKind::KwOr) {
            self.advance();
            let rhs = self.parse_and()?;
            lhs = Expr::Binary(BinOp::Or, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_eq()?;
        while matches!(self.cur().kind, TokenKind::AndAnd | TokenKind::KwAnd) {
            self.advance();
            let rhs = self.parse_eq()?;
            lhs = Expr::Binary(BinOp::And, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_cmp()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::EqEq => BinOp::Eq,
                TokenKind::NotEq => BinOp::Ne,
                TokenKind::EqTilde => BinOp::Match,
                TokenKind::BangTilde => BinOp::NotMatch,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_cmp()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_bitor()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Lt => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_bitor()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_bitor(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_bitand()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Pipe if !self.in_block_params => BinOp::BitOr,
                TokenKind::Caret => BinOp::BitXor,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_bitand()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_bitand(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_shift()?;
        while matches!(self.cur().kind, TokenKind::Amp) {
            self.advance();
            let rhs = self.parse_shift()?;
            lhs = Expr::Binary(BinOp::BitAnd, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Shl => BinOp::Shl,
                TokenKind::Shr => BinOp::Shr,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_add()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_mul()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_unary()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, RubyFrontendError> {
        match self.cur().kind {
            TokenKind::Minus => {
                self.advance();
                Ok(Expr::Unary(UnaryOp::Neg, Box::new(self.parse_unary()?)))
            }
            TokenKind::Bang | TokenKind::KwNot => {
                self.advance();
                Ok(Expr::Unary(UnaryOp::Not, Box::new(self.parse_unary()?)))
            }
            TokenKind::Tilde => {
                self.advance();
                Ok(Expr::Unary(UnaryOp::BitNot, Box::new(self.parse_unary()?)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_arg_list(
        &mut self,
    ) -> Result<(Vec<Expr>, Vec<(String, Expr)>, Option<Box<Expr>>), RubyFrontendError> {
        let line = self.cur().line;
        self.advance(); // consume '('
        let mut args = Vec::new();
        let mut kw_args = Vec::new();
        let mut block_arg = None;
        if !matches!(self.cur().kind, TokenKind::RParen) {
            loop {
                if matches!(self.cur().kind, TokenKind::Amp) {
                    self.advance();
                    block_arg = Some(Box::new(self.parse_expr()?));
                    break;
                }
                if matches!(self.cur().kind, TokenKind::StarStar) {
                    self.advance();
                    let kv = self.parse_expr()?;
                    kw_args.push(("**".to_string(), Expr::DoubleSplat(Box::new(kv))));
                } else if matches!(self.cur().kind, TokenKind::Star) {
                    if !kw_args.is_empty() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: splat positional argument cannot follow keyword arguments"
                        )));
                    }
                    self.advance();
                    args.push(Expr::Splat(Box::new(self.parse_expr()?)));
                } else if matches!(self.cur().kind, TokenKind::Ident(_))
                    && matches!(self.peek(1), TokenKind::Colon)
                {
                    let TokenKind::Ident(kname) = self.advance().kind else {
                        unreachable!();
                    };
                    self.advance(); // ':'
                    let kval = self.parse_expr()?;
                    kw_args.push((kname, kval));
                } else {
                    if !kw_args.is_empty() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: positional argument cannot follow keyword arguments"
                        )));
                    }
                    args.push(self.parse_expr()?);
                }
                if matches!(self.cur().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        if !matches!(self.cur().kind, TokenKind::RParen) {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected ')' closing call arguments"
            )));
        }
        self.advance();
        Ok((args, kw_args, block_arg))
    }

    fn parse_block_expr(&mut self) -> Result<Option<Block>, RubyFrontendError> {
        let end_tok = match self.cur().kind {
            TokenKind::LBrace => TokenKind::RBrace,
            TokenKind::KwDo => TokenKind::KwEnd,
            _ => return Ok(None),
        };
        let line = self.cur().line;
        self.advance(); // consume '{' or 'do'
        self.skip_newlines();
        let mut params = Vec::new();
        let mut rest_param: Option<String> = None;
        if matches!(self.cur().kind, TokenKind::OrOr) {
            self.advance();
            self.skip_newlines();
        } else if matches!(self.cur().kind, TokenKind::Pipe) {
            self.advance();
            let mut seen_default = false;
            if !matches!(self.cur().kind, TokenKind::Pipe) {
                loop {
                    if matches!(self.cur().kind, TokenKind::Star) {
                        self.advance();
                        let rname = match self.advance().kind {
                            TokenKind::Ident(name) => name,
                            other => {
                                return Err(RubyFrontendError::new(format!(
                                    "line {line}: expected rest block parameter name, got {other:?}"
                                )))
                            }
                        };
                        rest_param = Some(rname);
                        if matches!(self.cur().kind, TokenKind::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                        continue;
                    }
                    let pname = match self.advance().kind {
                        TokenKind::Ident(name) => name,
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: expected block parameter name, got {other:?}"
                            )))
                        }
                    };
                    let default = if matches!(self.cur().kind, TokenKind::Eq) {
                        self.advance();
                        seen_default = true;
                        let prev = self.in_block_params;
                        self.in_block_params = true;
                        let d = self.parse_expr();
                        self.in_block_params = prev;
                        Some(d?)
                    } else {
                        if seen_default {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: required block parameter '{pname}' cannot follow optional parameter"
                            )));
                        }
                        None
                    };
                    params.push(ParamSpec {
                        name: pname,
                        default,
                    });
                    if matches!(self.cur().kind, TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
            if !matches!(self.cur().kind, TokenKind::Pipe) {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected '|' closing block parameter"
                )));
            }
            self.advance();
            self.skip_newlines();
        }
        let body = self.parse_block(core::slice::from_ref(&end_tok))?;
        if self.cur().kind != end_tok {
            return Err(RubyFrontendError::new(format!(
                "line {line}: expected closing {end_tok:?} for block"
            )));
        }
        self.advance();
        Ok(Some(Block {
            params,
            rest_param,
            body,
            closure_id: None,
        }))
    }

    fn parse_postfix(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.cur().kind {
                TokenKind::Dot | TokenKind::AmpDot | TokenKind::ColonColon
                    if !matches!(self.cur().kind, TokenKind::ColonColon)
                        || (matches!(expr, Expr::Const(_))
                            && matches!(self.peek(1), TokenKind::Ident(_))) =>
                {
                    let is_safe = matches!(self.cur().kind, TokenKind::AmpDot);
                    let is_colon = matches!(self.cur().kind, TokenKind::ColonColon);
                    self.advance();
                    let line = self.cur().line;
                    if !is_colon && matches!(self.cur().kind, TokenKind::LParen) {
                        let (args, kw_args, block_arg) = self.parse_arg_list()?;
                        let block = self.parse_block_expr()?;
                        if block.is_some() && block_arg.is_some() {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: both block arg and actual block given"
                            )));
                        }
                        expr = if is_safe {
                            Expr::SafeCall {
                                receiver: Box::new(expr),
                                method: "call".to_string(),
                                args,
                                kw_args,
                                block,
                                block_arg,
                            }
                        } else {
                            Expr::MethodCall {
                                receiver: Box::new(expr),
                                method: "call".to_string(),
                                args,
                                kw_args,
                                block,
                                block_arg,
                            }
                        };
                        continue;
                    }
                    let method = match self.advance().kind {
                        TokenKind::Ident(m) => m,
                        other => match other.keyword_str() {
                            Some(kw) => kw.to_string(),
                            None => {
                                return Err(RubyFrontendError::new(format!(
                                    "line {line}: expected method name after '{}', got {other:?}",
                                    if is_safe { "&." } else { "." }
                                )))
                            }
                        },
                    };
                    let (args, kw_args, block_arg) = if matches!(self.cur().kind, TokenKind::LParen)
                    {
                        self.parse_arg_list()?
                    } else if self.cur().line == line
                        && matches!(
                            self.cur().kind,
                            TokenKind::Ident(_)
                                | TokenKind::Ivar(_)
                                | TokenKind::Const(_)
                                | TokenKind::Sym(_)
                                | TokenKind::Str(_)
                                | TokenKind::Int(_)
                                | TokenKind::Float(_)
                                | TokenKind::KwTrue
                                | TokenKind::KwFalse
                                | TokenKind::KwNil
                                | TokenKind::KwSelf
                        )
                    {
                        let mut uargs = Vec::new();
                        loop {
                            uargs.push(self.parse_expr()?);
                            if matches!(self.cur().kind, TokenKind::Comma) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        (uargs, Vec::new(), None)
                    } else {
                        (Vec::new(), Vec::new(), None)
                    };
                    let block = self.parse_block_expr()?;
                    if block.is_some() && block_arg.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: both block arg and actual block given"
                        )));
                    }
                    if !is_safe && method == "new" {
                        match &expr {
                            Expr::Const(name) | Expr::Var(name) if name == "Proc" => {
                                let Some(blk) = block else {
                                    return Err(RubyFrontendError::new(format!(
                                        "line {line}: Proc.new requires a block"
                                    )));
                                };
                                if !args.is_empty() || !kw_args.is_empty() || block_arg.is_some() {
                                    return Err(RubyFrontendError::new(format!(
                                        "line {line}: Proc.new takes no positional args"
                                    )));
                                }
                                expr = Expr::Lambda {
                                    params: blk.params,
                                    rest_param: blk.rest_param,
                                    kw_rest_param: None,
                                    body: blk.body,
                                    closure_id: 0,
                                };
                                continue;
                            }
                            Expr::Const(name) | Expr::Var(name)
                                if block.is_none()
                                    && block_arg.is_none()
                                    && name.starts_with(|c: char| c.is_ascii_uppercase()) =>
                            {
                                expr = Expr::NewObject {
                                    class_name: name.clone(),
                                    args,
                                    kw_args,
                                };
                                continue;
                            }
                            _ => {}
                        }
                    }
                    expr = if is_safe {
                        Expr::SafeCall {
                            receiver: Box::new(expr),
                            method,
                            args,
                            kw_args,
                            block,
                            block_arg,
                        }
                    } else {
                        Expr::MethodCall {
                            receiver: Box::new(expr),
                            method,
                            args,
                            kw_args,
                            block,
                            block_arg,
                        }
                    };
                }
                TokenKind::LBracket => {
                    let line = self.cur().line;
                    self.advance();
                    let key = self.parse_expr()?;
                    if !matches!(self.cur().kind, TokenKind::RBracket) {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: expected ']' after index expression"
                        )));
                    }
                    self.advance();
                    expr = Expr::Index(Box::new(expr), Box::new(key));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, RubyFrontendError> {
        if matches!(self.cur().kind, TokenKind::KwIf) {
            let Stmt::If {
                cond,
                then_body,
                else_body,
            } = self.parse_if(false)?
            else {
                unreachable!();
            };
            return Ok(Expr::If {
                cond: Box::new(cond),
                then_body,
                else_body,
            });
        }
        if matches!(self.cur().kind, TokenKind::KwUnless) {
            let Stmt::If {
                cond,
                then_body,
                else_body,
            } = self.parse_if(true)?
            else {
                unreachable!();
            };
            return Ok(Expr::If {
                cond: Box::new(cond),
                then_body,
                else_body,
            });
        }
        if matches!(self.cur().kind, TokenKind::KwCase) {
            return self.parse_case();
        }
        if matches!(self.cur().kind, TokenKind::KwBegin) {
            return self.parse_begin();
        }
        let tok = self.advance();
        match tok.kind {
            TokenKind::Int(n) => Ok(Expr::Int(n)),
            TokenKind::Float(f) => Ok(Expr::Float(f)),
            TokenKind::KwTrue => Ok(Expr::Bool(true)),
            TokenKind::KwFalse => Ok(Expr::Bool(false)),
            TokenKind::KwNil => Ok(Expr::Nil),
            TokenKind::KwSelf => Ok(Expr::SelfRef),
            TokenKind::Sym(s) => Ok(Expr::Sym(s)),
            TokenKind::Str(s) => Ok(Expr::Str(s)),
            TokenKind::Regex(pattern, flags) => Ok(Expr::Regex { pattern, flags }),
            TokenKind::Ivar(s) => Ok(Expr::Ivar(s)),
            TokenKind::KwDefined => {
                if matches!(self.cur().kind, TokenKind::LParen) {
                    self.advance();
                    let inner = self.parse_expr()?;
                    if !matches!(self.cur().kind, TokenKind::RParen) {
                        return Err(RubyFrontendError::new(format!(
                            "line {}: expected ')' after defined?(...)",
                            tok.line
                        )));
                    }
                    self.advance();
                    Ok(Expr::Defined(Box::new(inner)))
                } else {
                    let inner = self.parse_unary()?;
                    Ok(Expr::Defined(Box::new(inner)))
                }
            }
            TokenKind::Const(mut c) => {
                while matches!(self.cur().kind, TokenKind::ColonColon) {
                    if matches!(self.peek(1), TokenKind::Ident(_)) {
                        break;
                    }
                    self.advance();
                    match self.advance().kind {
                        TokenKind::Const(part) => {
                            c.push_str("::");
                            c.push_str(&part);
                        }
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {}: expected constant name after '::', got {other:?}",
                                self.cur().line
                            )))
                        }
                    }
                }
                Ok(Expr::Const(c))
            }
            TokenKind::ThinArrow => {
                let line = tok.line;
                let mut params = Vec::new();
                let mut rest_param: Option<String> = None;
                let mut kw_rest_param: Option<String> = None;
                if matches!(self.cur().kind, TokenKind::LParen) {
                    self.advance();
                    let mut seen_default = false;
                    if !matches!(self.cur().kind, TokenKind::RParen) {
                        loop {
                            if matches!(self.cur().kind, TokenKind::StarStar) {
                                self.advance();
                                let kname = match self.advance().kind {
                                    TokenKind::Ident(p) => p,
                                    other => {
                                        return Err(RubyFrontendError::new(format!(
                                            "line {line}: expected kwrest lambda param, got {other:?}"
                                        )))
                                    }
                                };
                                kw_rest_param = Some(kname);
                                if matches!(self.cur().kind, TokenKind::Comma) {
                                    self.advance();
                                    continue;
                                } else {
                                    break;
                                }
                            }
                            if matches!(self.cur().kind, TokenKind::Star) {
                                self.advance();
                                let rname = match self.advance().kind {
                                    TokenKind::Ident(p) => p,
                                    other => {
                                        return Err(RubyFrontendError::new(format!(
                                            "line {line}: expected rest lambda param, got {other:?}"
                                        )))
                                    }
                                };
                                rest_param = Some(rname);
                                if matches!(self.cur().kind, TokenKind::Comma) {
                                    self.advance();
                                    continue;
                                } else {
                                    break;
                                }
                            }
                            let pname = match self.advance().kind {
                                TokenKind::Ident(p) => p,
                                other => {
                                    return Err(RubyFrontendError::new(format!(
                                        "line {line}: expected lambda param name, got {other:?}"
                                    )))
                                }
                            };
                            let default = if matches!(self.cur().kind, TokenKind::Eq) {
                                self.advance();
                                seen_default = true;
                                Some(self.parse_expr()?)
                            } else {
                                if seen_default {
                                    return Err(RubyFrontendError::new(format!(
                                        "line {line}: required lambda param '{pname}' cannot follow optional param"
                                    )));
                                }
                                None
                            };
                            params.push(ParamSpec {
                                name: pname,
                                default,
                            });
                            if matches!(self.cur().kind, TokenKind::Comma) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.cur().kind, TokenKind::RParen) {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: expected ')' after lambda params"
                        )));
                    }
                    self.advance();
                } else if matches!(self.cur().kind, TokenKind::Ident(_) | TokenKind::Star | TokenKind::StarStar) {
                    loop {
                        if matches!(self.cur().kind, TokenKind::StarStar) {
                            self.advance();
                            let TokenKind::Ident(kname) = self.advance().kind else {
                                return Err(RubyFrontendError::new(format!(
                                    "line {line}: expected kwrest lambda param"
                                )));
                            };
                            kw_rest_param = Some(kname);
                        } else if matches!(self.cur().kind, TokenKind::Star) {
                            self.advance();
                            let TokenKind::Ident(rname) = self.advance().kind else {
                                return Err(RubyFrontendError::new(format!(
                                    "line {line}: expected rest lambda param"
                                )));
                            };
                            rest_param = Some(rname);
                        } else {
                            let TokenKind::Ident(pname) = self.advance().kind else {
                                unreachable!();
                            };
                            params.push(ParamSpec {
                                name: pname,
                                default: None,
                            });
                        }
                        if matches!(self.cur().kind, TokenKind::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                }
                let Some(blk) = self.parse_block_expr()? else {
                    return Err(RubyFrontendError::new(format!(
                        "line {line}: expected '{{ ... }}' or 'do ... end' body after '->'"
                    )));
                };
                if !blk.params.is_empty() || blk.rest_param.is_some() {
                    if !params.is_empty() || rest_param.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {line}: duplicate parameter list in '->' lambda"
                        )));
                    }
                    params = blk.params;
                    rest_param = blk.rest_param;
                }
                Ok(Expr::Lambda {
                    params,
                    rest_param,
                    kw_rest_param,
                    body: blk.body,
                    closure_id: 0,
                })
            }
            TokenKind::KwYield => {
                let mut args = Vec::new();
                if matches!(self.cur().kind, TokenKind::LParen) {
                    let (a, kw, ba) = self.parse_arg_list()?;
                    if !kw.is_empty() {
                        return Err(RubyFrontendError::new(format!(
                            "line {}: keyword args not valid in yield",
                            tok.line
                        )));
                    }
                    if ba.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {}: '&block' not valid in yield",
                            tok.line
                        )));
                    }
                    args = a;
                } else if !matches!(
                    self.cur().kind,
                    TokenKind::Newline
                        | TokenKind::Eof
                        | TokenKind::KwEnd
                        | TokenKind::KwElse
                        | TokenKind::KwElsif
                        | TokenKind::KwWhen
                        | TokenKind::KwRescue
                        | TokenKind::KwEnsure
                        | TokenKind::KwIf
                        | TokenKind::KwUnless
                        | TokenKind::RBrace
                        | TokenKind::RParen
                        | TokenKind::Comma
                ) {
                    args.push(self.parse_expr()?);
                }
                Ok(Expr::Yield(args))
            }
            TokenKind::KwSuper => {
                let (explicit_args, kw_args, block_arg) =
                    if matches!(self.cur().kind, TokenKind::LParen) {
                        let (a, kw, ba) = self.parse_arg_list()?;
                        (Some(a), kw, ba)
                    } else {
                        (None, Vec::new(), None)
                    };
                let block = self.parse_block_expr()?;
                if block.is_some() && block_arg.is_some() {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: both block arg and actual block given to super",
                        tok.line
                    )));
                }
                Ok(Expr::Super {
                    explicit_args,
                    kw_args,
                    block,
                    block_arg,
                })
            }
            TokenKind::Ident(name) => {
                if name == "block_given?" {
                    if matches!(self.cur().kind, TokenKind::LParen) {
                        let (a, kw, ba) = self.parse_arg_list()?;
                        if !a.is_empty() || !kw.is_empty() || ba.is_some() {
                            return Err(RubyFrontendError::new(format!(
                                "line {}: block_given? takes 0 arguments",
                                tok.line
                            )));
                        }
                    }
                    return Ok(Expr::BlockGiven);
                }
                if (name == "lambda" || name == "proc")
                    && matches!(self.cur().kind, TokenKind::LBrace | TokenKind::KwDo)
                {
                    let blk = self.parse_block_expr()?.unwrap();
                    return Ok(Expr::Lambda {
                        params: blk.params,
                        rest_param: blk.rest_param,
                        kw_rest_param: None,
                        body: blk.body,
                        closure_id: 0,
                    });
                }
                if matches!(self.cur().kind, TokenKind::LParen) {
                    let (args, kw_args, block_arg) = self.parse_arg_list()?;
                    let block = self.parse_block_expr()?;
                    if block.is_some() && block_arg.is_some() {
                        return Err(RubyFrontendError::new(format!(
                            "line {}: both block arg and actual block given",
                            tok.line
                        )));
                    }
                    Ok(Expr::Call {
                        name,
                        args,
                        kw_args,
                        block,
                        block_arg,
                    })
                } else if matches!(self.cur().kind, TokenKind::LBrace | TokenKind::KwDo) {
                    let block = self.parse_block_expr()?;
                    Ok(Expr::Call {
                        name,
                        args: Vec::new(),
                        kw_args: Vec::new(),
                        block,
                        block_arg: None,
                    })
                } else {
                    Ok(Expr::Var(name))
                }
            }
            TokenKind::LParen => {
                let prev = self.in_block_params;
                self.in_block_params = false;
                let inner = self.parse_expr();
                self.in_block_params = prev;
                let inner = inner?;
                if !matches!(self.cur().kind, TokenKind::RParen) {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: expected ')'",
                        self.cur().line
                    )));
                }
                self.advance();
                Ok(inner)
            }
            TokenKind::LBracket => {
                let mut items = Vec::new();
                if !matches!(self.cur().kind, TokenKind::RBracket) {
                    loop {
                        if matches!(self.cur().kind, TokenKind::Star) {
                            self.advance();
                            items.push(Expr::Splat(Box::new(self.parse_expr()?)));
                        } else {
                            items.push(self.parse_expr()?);
                        }
                        if matches!(self.cur().kind, TokenKind::Comma) {
                            self.advance();
                            if matches!(self.cur().kind, TokenKind::RBracket) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                if !matches!(self.cur().kind, TokenKind::RBracket) {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: expected ']'",
                        self.cur().line
                    )));
                }
                self.advance();
                Ok(Expr::Array(items))
            }
            TokenKind::LBrace => {
                let mut entries = Vec::new();
                self.skip_newlines();
                if !matches!(self.cur().kind, TokenKind::RBrace) {
                    loop {
                        self.skip_newlines();
                        let (k, v) = if matches!(self.cur().kind, TokenKind::StarStar) {
                            self.advance();
                            let h = self.parse_expr()?;
                            (Expr::DoubleSplat(Box::new(h)), Expr::Nil)
                        } else if matches!(self.cur().kind, TokenKind::Ident(_))
                            && matches!(self.peek(1), TokenKind::Colon)
                        {
                            let key_name = match self.advance().kind {
                                TokenKind::Ident(s) => s,
                                _ => unreachable!(),
                            };
                            self.advance(); // :
                            let val = self.parse_expr()?;
                            (Expr::Sym(key_name), val)
                        } else {
                            let k = self.parse_expr()?;
                            if !matches!(self.cur().kind, TokenKind::FatArrow) {
                                return Err(RubyFrontendError::new(format!(
                                    "line {}: expected '=>' in Hash literal",
                                    self.cur().line
                                )));
                            }
                            self.advance();
                            let v = self.parse_expr()?;
                            (k, v)
                        };
                        entries.push((k, v));
                        self.skip_newlines();
                        if matches!(self.cur().kind, TokenKind::Comma) {
                            self.advance();
                            self.skip_newlines();
                            if matches!(self.cur().kind, TokenKind::RBrace) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                self.skip_newlines();
                if !matches!(self.cur().kind, TokenKind::RBrace) {
                    return Err(RubyFrontendError::new(format!(
                        "line {}: expected '}}'",
                        self.cur().line
                    )));
                }
                self.advance();
                Ok(Expr::Hash(entries))
            }
            other => Err(RubyFrontendError::new(format!(
                "line {}: unexpected token {other:?} in expression",
                tok.line
            ))),
        }
    }
}
