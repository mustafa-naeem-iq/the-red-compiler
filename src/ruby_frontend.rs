use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use crate::actor::{
    ActorId, ActorSystem, ACTOR_HELPER_ARR_NEW, ACTOR_HELPER_ARR_PUSH, ACTOR_HELPER_CRASH,
    ACTOR_HELPER_INDEX_GET, ACTOR_HELPER_INDEX_SET, ACTOR_HELPER_INT_DIV, ACTOR_HELPER_INT_MOD,
    ACTOR_HELPER_LEN, ACTOR_HELPER_MAP_NEW, ACTOR_HELPER_MAP_SET, ACTOR_HELPER_OBJ_GET_FIELD,
    ACTOR_HELPER_OBJ_NEW, ACTOR_HELPER_OBJ_SET_FIELD, ACTOR_HELPER_PUSH, ACTOR_HELPER_PUSH_ARG,
    ACTOR_HELPER_PUTS, ACTOR_HELPER_SELF_PID, ACTOR_HELPER_SEND, ACTOR_HELPER_SEND_AFTER,
    ACTOR_HELPER_SPAWN, ACTOR_HELPER_STR_CONCAT, ACTOR_HELPER_STR_CONTAINS,
    ACTOR_HELPER_STR_FREEZE, ACTOR_HELPER_STR_FROM_SYM, ACTOR_HELPER_TCP_CLOSE,
    ACTOR_HELPER_TCP_LISTEN, ACTOR_HELPER_TCP_LOCAL_PORT, ACTOR_HELPER_TCP_WRITE,
    ACTOR_HELPER_TO_STR, ACTOR_HELPER_VAL_EQ,
};
use crate::hash::{SlotId, SlotKey};
use crate::ir::{IrBuilder, IrFunction, LabelId, SelectCond, VReg};
use crate::slab::CoatQuality;
use crate::value::{intern_symbol, DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RubyFrontendError {
    pub message: String,
}

impl RubyFrontendError {
    fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl fmt::Display for RubyFrontendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for RubyFrontendError {}

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Int(i64),
    Str(String),
    Sym(String),
    Ident(String),
    Const(String),
    Ivar(String),
    KwDef,
    KwClass,
    KwEnd,
    KwIf,
    KwElsif,
    KwElse,
    KwUnless,
    KwWhile,
    KwReturn,
    KwTrue,
    KwFalse,
    KwNil,
    KwSelf,
    KwAnd,
    KwOr,
    KwNot,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Eq,
    PlusEq,
    MinusEq,
    Shl,
    FatArrow,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Dot,
    Newline,
    Eof,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    line: usize,
}

fn tokenize(source: &str) -> Result<Vec<Token>, RubyFrontendError> {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut tokens = Vec::new();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;

    let is_continuation_prev = |toks: &[Token]| -> bool {
        matches!(
            toks.last().map(|t| &t.kind),
            Some(
                TokenKind::Plus
                    | TokenKind::Minus
                    | TokenKind::Star
                    | TokenKind::Slash
                    | TokenKind::Percent
                    | TokenKind::EqEq
                    | TokenKind::NotEq
                    | TokenKind::Lt
                    | TokenKind::Le
                    | TokenKind::Gt
                    | TokenKind::Ge
                    | TokenKind::AndAnd
                    | TokenKind::OrOr
                    | TokenKind::Eq
                    | TokenKind::PlusEq
                    | TokenKind::MinusEq
                    | TokenKind::Shl
                    | TokenKind::FatArrow
                    | TokenKind::Comma
                    | TokenKind::Dot
            )
        )
    };

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'\n' | b';' => {
                if b == b'\n' {
                    line += 1;
                }
                if paren_depth == 0
                    && bracket_depth == 0
                    && brace_depth == 0
                    && !is_continuation_prev(&tokens)
                {
                    if !matches!(
                        tokens.last().map(|t| &t.kind),
                        Some(TokenKind::Newline) | None
                    ) {
                        tokens.push(Token {
                            kind: TokenKind::Newline,
                            line,
                        });
                    }
                }
                i += 1;
            }
            b'(' => {
                paren_depth += 1;
                tokens.push(Token {
                    kind: TokenKind::LParen,
                    line,
                });
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                tokens.push(Token {
                    kind: TokenKind::RParen,
                    line,
                });
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                tokens.push(Token {
                    kind: TokenKind::LBracket,
                    line,
                });
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                tokens.push(Token {
                    kind: TokenKind::RBracket,
                    line,
                });
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                tokens.push(Token {
                    kind: TokenKind::LBrace,
                    line,
                });
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                tokens.push(Token {
                    kind: TokenKind::RBrace,
                    line,
                });
                i += 1;
            }
            b',' => {
                tokens.push(Token {
                    kind: TokenKind::Comma,
                    line,
                });
                i += 1;
            }
            b'.' => {
                tokens.push(Token {
                    kind: TokenKind::Dot,
                    line,
                });
                i += 1;
            }
            b'"' | b'\'' => {
                let quote = b;
                let start_line = line;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if quote == b'"' && c == b'\\' {
                        i += 1;
                        if i >= bytes.len() {
                            return Err(RubyFrontendError::new(format!(
                                "line {start_line}: unterminated string escape"
                            )));
                        }
                        match bytes[i] {
                            b'n' => s.push('\n'),
                            b'r' => s.push('\r'),
                            b't' => s.push('\t'),
                            b'\\' => s.push('\\'),
                            b'"' => s.push('"'),
                            b'\'' => s.push('\''),
                            b'0' => s.push('\0'),
                            other => s.push(other as char),
                        }
                        i += 1;
                    } else if quote == b'\'' && c == b'\\' && i + 1 < bytes.len() {
                        let next = bytes[i + 1];
                        if next == b'\'' || next == b'\\' {
                            s.push(next as char);
                            i += 2;
                        } else {
                            s.push('\\');
                            i += 1;
                        }
                    } else {
                        let ch = source[i..].chars().next().unwrap();
                        if ch == '\n' {
                            line += 1;
                        }
                        s.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if !closed {
                    return Err(RubyFrontendError::new(format!(
                        "line {start_line}: unterminated string literal"
                    )));
                }
                tokens.push(Token {
                    kind: TokenKind::Str(s),
                    line: start_line,
                });
            }
            b':' => {
                i += 1;
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || bytes[i] == b'?'
                        || bytes[i] == b'!')
                {
                    i += 1;
                }
                if i == start {
                    return Err(RubyFrontendError::new(format!(
                        "line {line}: expected symbol name after ':'"
                    )));
                }
                let name = String::from_utf8_lossy(&bytes[start..i]).into_owned();
                tokens.push(Token {
                    kind: TokenKind::Sym(name),
                    line,
                });
            }
            b'@' => {
                i += 1;
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i == start {
                    return Err(RubyFrontendError::new(format!(
                        "line {line}: expected instance variable name after '@'"
                    )));
                }
                let name = format!("@{}", String::from_utf8_lossy(&bytes[start..i]));
                tokens.push(Token {
                    kind: TokenKind::Ivar(name),
                    line,
                });
            }
            b'0'..=b'9' => {
                let start = i;
                let mut val: i64 = 0;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    if bytes[i] != b'_' {
                        let d = (bytes[i] - b'0') as i64;
                        val = val
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(d))
                            .ok_or_else(|| {
                                RubyFrontendError::new(format!("line {line}: integer overflow"))
                            })?;
                    }
                    i += 1;
                }
                if i == start {
                    return Err(RubyFrontendError::new(format!("line {line}: bad integer")));
                }
                tokens.push(Token {
                    kind: TokenKind::Int(val),
                    line,
                });
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = i;
                let is_upper = bytes[i].is_ascii_uppercase();
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'?' || bytes[i] == b'!') {
                    i += 1;
                }
                let word = String::from_utf8_lossy(&bytes[start..i]).into_owned();
                let kind = match word.as_str() {
                    "def" => TokenKind::KwDef,
                    "class" => TokenKind::KwClass,
                    "end" => TokenKind::KwEnd,
                    "if" => TokenKind::KwIf,
                    "elsif" => TokenKind::KwElsif,
                    "else" => TokenKind::KwElse,
                    "unless" => TokenKind::KwUnless,
                    "while" => TokenKind::KwWhile,
                    "return" => TokenKind::KwReturn,
                    "true" => TokenKind::KwTrue,
                    "false" => TokenKind::KwFalse,
                    "nil" => TokenKind::KwNil,
                    "self" => TokenKind::KwSelf,
                    "and" => TokenKind::KwAnd,
                    "or" => TokenKind::KwOr,
                    "not" => TokenKind::KwNot,
                    _ if is_upper => TokenKind::Const(word),
                    _ => TokenKind::Ident(word),
                };
                tokens.push(Token { kind, line });
            }
            b'+' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::PlusEq,
                        line,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Plus,
                        line,
                    });
                    i += 1;
                }
            }
            b'-' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::MinusEq,
                        line,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Minus,
                        line,
                    });
                    i += 1;
                }
            }
            b'*' => {
                tokens.push(Token {
                    kind: TokenKind::Star,
                    line,
                });
                i += 1;
            }
            b'/' => {
                tokens.push(Token {
                    kind: TokenKind::Slash,
                    line,
                });
                i += 1;
            }
            b'%' => {
                tokens.push(Token {
                    kind: TokenKind::Percent,
                    line,
                });
                i += 1;
            }
            b'=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::EqEq,
                        line,
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::FatArrow,
                        line,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Eq,
                        line,
                    });
                    i += 1;
                }
            }
            b'!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::NotEq,
                        line,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Bang,
                        line,
                    });
                    i += 1;
                }
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::Le,
                        line,
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'<' {
                    tokens.push(Token {
                        kind: TokenKind::Shl,
                        line,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Lt,
                        line,
                    });
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::Ge,
                        line,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Gt,
                        line,
                    });
                    i += 1;
                }
            }
            b'&' if i + 1 < bytes.len() && bytes[i + 1] == b'&' => {
                tokens.push(Token {
                    kind: TokenKind::AndAnd,
                    line,
                });
                i += 2;
            }
            b'|' if i + 1 < bytes.len() && bytes[i + 1] == b'|' => {
                tokens.push(Token {
                    kind: TokenKind::OrOr,
                    line,
                });
                i += 2;
            }
            other => {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: unexpected character '{}'",
                    other as char
                )));
            }
        }
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        line,
    });
    Ok(tokens)
}

#[derive(Clone, Debug)]
struct Program {
    classes: Vec<ClassDef>,
    functions: Vec<FnDef>,
    top_level: Vec<Stmt>,
}

#[derive(Clone, Debug)]
struct ClassDef {
    name: String,
    methods: Vec<FnDef>,
}

#[derive(Clone, Debug)]
struct FnDef {
    name: String,
    params: Vec<String>,
    body: Vec<Stmt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Shl,
}

#[derive(Clone, Debug)]
enum Stmt {
    Assign {
        name: String,
        value: Expr,
    },
    CompoundAssign {
        name: String,
        op: BinOp,
        value: Expr,
    },
    IvarAssign {
        name: String,
        value: Expr,
    },
    IvarCompoundAssign {
        name: String,
        op: BinOp,
        value: Expr,
    },
    IndexAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64),
    Bool(bool),
    Nil,
    Sym(String),
    Str(String),
    Var(String),
    Ivar(String),
    SelfRef,
    Array(Vec<Expr>),
    Hash(Vec<(Expr, Expr)>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Call {
        name: String,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
    },
    NewObject {
        class_name: String,
        args: Vec<Expr>,
    },
    If {
        cond: Box<Expr>,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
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
            | TokenKind::KwElsif => {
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

    fn parse_program(&mut self) -> Result<Program, RubyFrontendError> {
        let mut classes = Vec::new();
        let mut functions = Vec::new();
        let mut top_level = Vec::new();

        loop {
            self.skip_newlines();
            match self.cur().kind {
                TokenKind::Eof => break,
                TokenKind::KwClass => classes.push(self.parse_class()?),
                TokenKind::KwDef => functions.push(self.parse_def()?),
                _ => top_level.push(self.parse_stmt()?),
            }
        }

        Ok(Program {
            classes,
            functions,
            top_level,
        })
    }

    fn parse_class(&mut self) -> Result<ClassDef, RubyFrontendError> {
        let line = self.cur().line;
        self.advance();
        let name = match self.advance().kind {
            TokenKind::Const(c) => c,
            other => {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected class name constant, got {other:?}"
                )))
            }
        };
        self.skip_newlines();
        let mut methods = Vec::new();
        loop {
            self.skip_newlines();
            match &self.cur().kind {
                TokenKind::KwEnd => {
                    self.advance();
                    break;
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
        Ok(ClassDef { name, methods })
    }

    fn parse_def(&mut self) -> Result<FnDef, RubyFrontendError> {
        let line = self.cur().line;
        self.advance();
        let name = match self.advance().kind {
            TokenKind::Ident(s) => s,
            other => {
                return Err(RubyFrontendError::new(format!(
                    "line {line}: expected method name after def, got {other:?}"
                )))
            }
        };
        let mut params = Vec::new();
        if matches!(self.cur().kind, TokenKind::LParen) {
            self.advance();
            if !matches!(self.cur().kind, TokenKind::RParen) {
                loop {
                    match self.advance().kind {
                        TokenKind::Ident(p) => params.push(p),
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: expected param name, got {other:?}"
                            )))
                        }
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
                    "line {line}: expected ')' after params"
                )));
            }
            self.advance();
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
        Ok(FnDef { name, params, body })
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

    fn parse_stmt(&mut self) -> Result<Stmt, RubyFrontendError> {
        let stmt = match &self.cur().kind {
            TokenKind::KwIf => self.parse_if(false)?,
            TokenKind::KwUnless => self.parse_if(true)?,
            TokenKind::KwWhile => self.parse_while()?,
            TokenKind::KwReturn => {
                self.advance();
                if matches!(
                    self.cur().kind,
                    TokenKind::Newline
                        | TokenKind::Eof
                        | TokenKind::KwEnd
                        | TokenKind::KwElse
                        | TokenKind::KwElsif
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
                if matches!(self.peek(1), TokenKind::PlusEq | TokenKind::MinusEq) =>
            {
                let name = name.clone();
                self.advance();
                let op = if matches!(self.advance().kind, TokenKind::PlusEq) {
                    BinOp::Add
                } else {
                    BinOp::Sub
                };
                let value = self.parse_expr()?;
                Stmt::CompoundAssign { name, op, value }
            }
            TokenKind::Ivar(name) if matches!(self.peek(1), TokenKind::Eq) => {
                let name = name.clone();
                self.advance();
                self.advance();
                let value = self.parse_expr()?;
                Stmt::IvarAssign { name, value }
            }
            TokenKind::Ivar(name)
                if matches!(self.peek(1), TokenKind::PlusEq | TokenKind::MinusEq) =>
            {
                let name = name.clone();
                self.advance();
                let op = if matches!(self.advance().kind, TokenKind::PlusEq) {
                    BinOp::Add
                } else {
                    BinOp::Sub
                };
                let value = self.parse_expr()?;
                Stmt::IvarCompoundAssign { name, op, value }
            }
            _ => {
                let expr = self.parse_expr()?;
                if matches!(self.cur().kind, TokenKind::Eq) {
                    if let Expr::Index(target, key) = expr {
                        self.advance();
                        let value = self.parse_expr()?;
                        Stmt::IndexAssign {
                            target: *target,
                            key: *key,
                            value,
                        }
                    } else {
                        return Err(RubyFrontendError::new(format!(
                            "line {}: invalid assignment target",
                            self.cur().line
                        )));
                    }
                } else {
                    Stmt::Expr(expr)
                }
            }
        };
        self.expect_stmt_end()?;
        Ok(stmt)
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
        self.parse_or()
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
                _ => break,
            };
            self.advance();
            let rhs = self.parse_cmp()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_shl()?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Lt => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_shl()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_shl(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut lhs = self.parse_add()?;
        while matches!(self.cur().kind, TokenKind::Shl) {
            self.advance();
            let rhs = self.parse_add()?;
            lhs = Expr::Binary(BinOp::Shl, Box::new(lhs), Box::new(rhs));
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
            _ => self.parse_postfix(),
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Expr>, RubyFrontendError> {
        let line = self.cur().line;
        self.advance(); // consume '('
        let mut args = Vec::new();
        if !matches!(self.cur().kind, TokenKind::RParen) {
            loop {
                args.push(self.parse_expr()?);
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
        Ok(args)
    }

    fn parse_postfix(&mut self) -> Result<Expr, RubyFrontendError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.cur().kind {
                TokenKind::Dot => {
                    self.advance();
                    let line = self.cur().line;
                    let method = match self.advance().kind {
                        TokenKind::Ident(m) => m,
                        other => {
                            return Err(RubyFrontendError::new(format!(
                                "line {line}: expected method name after '.', got {other:?}"
                            )))
                        }
                    };
                    let args = if matches!(self.cur().kind, TokenKind::LParen) {
                        self.parse_arg_list()?
                    } else {
                        Vec::new()
                    };
                    if let Expr::Var(ref name) = expr {
                        if name.starts_with(|c: char| c.is_ascii_uppercase()) && method == "new" {
                            expr = Expr::NewObject {
                                class_name: name.clone(),
                                args,
                            };
                            continue;
                        }
                    }
                    expr = Expr::MethodCall {
                        receiver: Box::new(expr),
                        method,
                        args,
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
        let tok = self.advance();
        match tok.kind {
            TokenKind::Int(n) => Ok(Expr::Int(n)),
            TokenKind::KwTrue => Ok(Expr::Bool(true)),
            TokenKind::KwFalse => Ok(Expr::Bool(false)),
            TokenKind::KwNil => Ok(Expr::Nil),
            TokenKind::KwSelf => Ok(Expr::SelfRef),
            TokenKind::Sym(s) => Ok(Expr::Sym(s)),
            TokenKind::Str(s) => Ok(Expr::Str(s)),
            TokenKind::Ivar(s) => Ok(Expr::Ivar(s)),
            TokenKind::Const(c) => {
                if matches!(self.cur().kind, TokenKind::Dot) {
                    if let TokenKind::Ident(m) = self.peek(1) {
                        if m == "new" {
                            self.advance(); // .
                            self.advance(); // new
                            let args = if matches!(self.cur().kind, TokenKind::LParen) {
                                self.parse_arg_list()?
                            } else {
                                Vec::new()
                            };
                            return Ok(Expr::NewObject {
                                class_name: c,
                                args,
                            });
                        }
                    }
                }
                Ok(Expr::Sym(c))
            }
            TokenKind::Ident(name) => {
                if matches!(self.cur().kind, TokenKind::LParen) {
                    let args = self.parse_arg_list()?;
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Var(name))
                }
            }
            TokenKind::LParen => {
                let inner = self.parse_expr()?;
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
                        items.push(self.parse_expr()?);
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
                if !matches!(self.cur().kind, TokenKind::RBrace) {
                    loop {
                        let k = self.parse_expr()?;
                        if !matches!(self.cur().kind, TokenKind::FatArrow) {
                            return Err(RubyFrontendError::new(format!(
                                "line {}: expected '=>' in Hash literal",
                                self.cur().line
                            )));
                        }
                        self.advance();
                        let v = self.parse_expr()?;
                        entries.push((k, v));
                        if matches!(self.cur().kind, TokenKind::Comma) {
                            self.advance();
                            if matches!(self.cur().kind, TokenKind::RBrace) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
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

fn collect_symbols_in_expr(expr: &Expr, acc: &mut Vec<(String, u32)>) {
    match expr {
        Expr::Sym(s) | Expr::Str(s) => acc.push((s.clone(), intern_symbol(s))),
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
        Expr::Call { args, .. } => {
            for a in args {
                collect_symbols_in_expr(a, acc);
            }
        }
        Expr::MethodCall { receiver, args, .. } => {
            collect_symbols_in_expr(receiver, acc);
            for a in args {
                collect_symbols_in_expr(a, acc);
            }
        }
        Expr::NewObject { class_name, args } => {
            acc.push((class_name.clone(), intern_symbol(class_name)));
            for a in args {
                collect_symbols_in_expr(a, acc);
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
        Expr::Int(_) | Expr::Bool(_) | Expr::Nil | Expr::Var(_) | Expr::SelfRef => {}
    }
}

fn collect_symbols_in_stmts(stmts: &[Stmt], acc: &mut Vec<(String, u32)>) {
    for stmt in stmts {
        match stmt {
            Stmt::Assign { value, .. } | Stmt::CompoundAssign { value, .. } => {
                collect_symbols_in_expr(value, acc);
            }
            Stmt::IvarAssign { name, value } | Stmt::IvarCompoundAssign { name, value, .. } => {
                acc.push((name.clone(), intern_symbol(name)));
                collect_symbols_in_expr(value, acc);
            }
            Stmt::IndexAssign { target, key, value } => {
                collect_symbols_in_expr(target, acc);
                collect_symbols_in_expr(key, acc);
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
            Stmt::Return(Some(e)) | Stmt::Expr(e) => collect_symbols_in_expr(e, acc),
            Stmt::Return(None) => {}
        }
    }
}

fn compute_program_salt(prog: &Program) -> Vec<u8> {
    let mut syms = Vec::new();
    for c in &prog.classes {
        syms.push((c.name.clone(), intern_symbol(&c.name)));
        for m in &c.methods {
            collect_symbols_in_stmts(&m.body, &mut syms);
        }
    }
    for f in &prog.functions {
        collect_symbols_in_stmts(&f.body, &mut syms);
    }
    collect_symbols_in_stmts(&prog.top_level, &mut syms);

    let mut out = Vec::with_capacity(syms.len() * 8);
    for (_, id) in syms {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

struct SlotLayout {
    slot_names: Vec<String>,
    fn_slots: HashMap<String, SlotId>,
    class_slots: HashMap<(String, String), SlotId>,
    unique_method_slots: HashMap<String, Option<SlotId>>,
    entry_slot: SlotId,
}

fn build_slot_layout(prog: &Program) -> Result<SlotLayout, RubyFrontendError> {
    let mut slot_names = Vec::new();
    let mut fn_slots = HashMap::new();
    let mut class_slots = HashMap::new();
    let mut method_owners: HashMap<String, Vec<SlotId>> = HashMap::new();

    for c in &prog.classes {
        for m in &c.methods {
            let sid = slot_names.len() as SlotId;
            let full = format!("{}#{}", c.name, m.name);
            slot_names.push(full);
            class_slots.insert((c.name.clone(), m.name.clone()), sid);
            method_owners.entry(m.name.clone()).or_default().push(sid);
        }
    }

    for f in &prog.functions {
        if fn_slots.contains_key(&f.name) {
            return Err(RubyFrontendError::new(format!(
                "duplicate top-level function '{}'",
                f.name
            )));
        }
        let sid = slot_names.len() as SlotId;
        slot_names.push(f.name.clone());
        fn_slots.insert(f.name.clone(), sid);
    }

    let entry_slot = if !prog.top_level.is_empty() {
        let sid = slot_names.len() as SlotId;
        slot_names.push("__main__".to_string());
        sid
    } else if let Some(&sid) = fn_slots.get("main") {
        sid
    } else if let Some(&sid) = fn_slots.values().next() {
        sid
    } else if !slot_names.is_empty() {
        0
    } else {
        return Err(RubyFrontendError::new("empty Ruby program"));
    };

    let mut unique_method_slots = HashMap::new();
    for (mname, sids) in method_owners {
        if sids.len() == 1 {
            unique_method_slots.insert(mname, Some(sids[0]));
        } else {
            unique_method_slots.insert(mname, None);
        }
    }

    Ok(SlotLayout {
        slot_names,
        fn_slots,
        class_slots,
        unique_method_slots,
        entry_slot,
    })
}

struct FnLowerer<'a> {
    layout: &'a SlotLayout,
    b: IrBuilder,
    locals: HashMap<String, VReg>,
    var_classes: HashMap<String, String>,
    current_class: Option<String>,
    zero: VReg,
    one_raw: VReg,
    two_raw: VReg,
    nil: VReg,
    v_true: VReg,
    v_false: VReg,
    ret_val: VReg,
    ret_label: LabelId,
}

impl<'a> FnLowerer<'a> {
    fn new(layout: &'a SlotLayout, current_class: Option<String>) -> Self {
        let mut b = IrBuilder::new();
        let zero = b.const_i64(0);
        let one_raw = b.const_i64(1);
        let two_raw = b.const_i64(2);
        let nil = b.const_i64(RED_NIL);
        let v_true = b.const_i64(RED_TRUE);
        let v_false = b.const_i64(RED_FALSE);
        let ret_val = b.new_vreg();
        b.mov(ret_val, nil);
        let ret_label = b.new_label();
        Self {
            layout,
            b,
            locals: HashMap::new(),
            var_classes: HashMap::new(),
            current_class,
            zero,
            one_raw,
            two_raw,
            nil,
            v_true,
            v_false,
            ret_val,
            ret_label,
        }
    }

    fn get_or_alloc_local(&mut self, name: &str) -> VReg {
        if let Some(&v) = self.locals.get(name) {
            return v;
        }
        let v = self.b.new_vreg();
        self.b.mov(v, self.nil);
        self.locals.insert(name.to_string(), v);
        v
    }

    fn resolve_slot_target(&self, name: &str) -> Result<SlotId, RubyFrontendError> {
        if let Some(&sid) = self.layout.fn_slots.get(name) {
            return Ok(sid);
        }
        if let Some(&sid) = self
            .layout
            .class_slots
            .get(&(name.to_string(), "on_message".to_string()))
        {
            return Ok(sid);
        }
        Err(RubyFrontendError::new(format!(
            "unknown actor handler/function ':{name}'"
        )))
    }

    fn branch_on_ruby_truthy(&mut self, val: VReg, if_true: LabelId, if_false: LabelId) {
        let not_nil_mask = self.b.const_i64(!0x04i64);
        let masked = self.b.bit_and(val, not_nil_mask);
        self.b.branch_eq(masked, self.zero, if_false, if_true);
    }

    fn emit_sym_str(&mut self, text: &str) -> VReg {
        let sym_id = intern_symbol(text);
        let sym_v = self.b.const_i64(RedValue::from_symbol(sym_id).0);
        self.b
            .call_helper(ACTOR_HELPER_STR_FROM_SYM, sym_v, self.zero)
    }

    fn emit_tag_pid(&mut self, raw_pid: VReg) -> VReg {
        let shifted = self.b.shl_imm(raw_pid, 6);
        let tag = self.b.const_i64(0x0E);
        self.b.bit_or(shifted, tag)
    }

    fn infer_expr_class(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::SelfRef => self.current_class.clone(),
            Expr::Var(name) => self.var_classes.get(name).cloned(),
            Expr::NewObject { class_name, .. } => Some(class_name.clone()),
            _ => None,
        }
    }

    fn lower_if(
        &mut self,
        cond: &Expr,
        then_body: &[Stmt],
        else_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let cond_v = self.lower_expr(cond)?;
        let l_then = self.b.new_label();
        let l_else = self.b.new_label();
        let l_end = self.b.new_label();
        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);

        self.branch_on_ruby_truthy(cond_v, l_then, l_else);

        self.b.bind_label(l_then);
        let tv = self.lower_stmts(then_body)?;
        self.b.mov(res, tv);
        self.b.jump(l_end);

        self.b.bind_label(l_else);
        if !else_body.is_empty() {
            let ev = self.lower_stmts(else_body)?;
            self.b.mov(res, ev);
        }
        self.b.jump(l_end);

        self.b.bind_label(l_end);
        Ok(res)
    }

    fn lower_stmt(&mut self, stmt: &Stmt) -> Result<VReg, RubyFrontendError> {
        match stmt {
            Stmt::Assign { name, value } => {
                if let Some(cls) = self.infer_expr_class(value) {
                    self.var_classes.insert(name.clone(), cls);
                } else {
                    self.var_classes.remove(name);
                }
                let rv = self.lower_expr(value)?;
                let dst = self.get_or_alloc_local(name);
                self.b.mov(dst, rv);
                Ok(rv)
            }
            Stmt::CompoundAssign { name, op, value } => {
                let lhs_v = self.get_or_alloc_local(name);
                let rhs_v = self.lower_expr(value)?;
                let res = self.lower_binop(*op, lhs_v, rhs_v, None)?;
                self.b.mov(lhs_v, res);
                Ok(res)
            }
            Stmt::IvarAssign { name, value } => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let rv = self.lower_expr(value)?;
                let fld = self
                    .b
                    .const_i64(RedValue::from_symbol(intern_symbol(name)).0);
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, self.zero);
                self.b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, self_v, fld);
                Ok(rv)
            }
            Stmt::IvarCompoundAssign { name, op, value } => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let fld = self
                    .b
                    .const_i64(RedValue::from_symbol(intern_symbol(name)).0);
                let cur = self.b.call_helper(ACTOR_HELPER_OBJ_GET_FIELD, self_v, fld);
                let rhs = self.lower_expr(value)?;
                let res = self.lower_binop(*op, cur, rhs, None)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, res, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, self_v, fld);
                Ok(res)
            }
            Stmt::IndexAssign { target, key, value } => {
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                let vv = self.lower_expr(value)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_INDEX_SET, tv, kv))
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => self.lower_if(cond, then_body, else_body),
            Stmt::While { cond, body } => {
                let l_head = self.b.new_label();
                let l_body = self.b.new_label();
                let l_exit = self.b.new_label();

                self.b.bind_label(l_head);
                let cv = self.lower_expr(cond)?;
                self.branch_on_ruby_truthy(cv, l_body, l_exit);

                self.b.bind_label(l_body);
                let _ = self.lower_stmts(body)?;
                self.b.jump(l_head);

                self.b.bind_label(l_exit);
                Ok(self.nil)
            }
            Stmt::Return(expr) => {
                let rv = match expr {
                    Some(e) => self.lower_expr(e)?,
                    None => self.nil,
                };
                self.b.mov(self.ret_val, rv);
                self.b.jump(self.ret_label);
                Ok(rv)
            }
            Stmt::Expr(e) => self.lower_expr(e),
        }
    }

    fn lower_stmts(&mut self, stmts: &[Stmt]) -> Result<VReg, RubyFrontendError> {
        let mut last = self.nil;
        for s in stmts {
            last = self.lower_stmt(s)?;
        }
        Ok(last)
    }

    fn lower_binop(
        &mut self,
        op: BinOp,
        lhs: VReg,
        rhs: VReg,
        expr_hint: Option<(&Expr, &Expr)>,
    ) -> Result<VReg, RubyFrontendError> {
        match op {
            BinOp::Add => {
                if let Some((le, re)) = expr_hint {
                    if matches!(le, Expr::Str(_)) || matches!(re, Expr::Str(_)) {
                        return Ok(self.b.call_helper(ACTOR_HELPER_STR_CONCAT, lhs, rhs));
                    }
                    if matches!(le, Expr::Int(_)) && matches!(re, Expr::Int(_)) {
                        let t = self.b.sub(lhs, self.one_raw);
                        return Ok(self.b.add(t, rhs));
                    }
                }
                let and_bits = self.b.bit_and(lhs, rhs);
                let tag_bits = self.b.bit_and(and_bits, self.one_raw);
                let l_int = self.b.new_label();
                let l_str = self.b.new_label();
                let l_done = self.b.new_label();
                let out = self.b.new_vreg();
                self.b.branch_eq(tag_bits, self.one_raw, l_int, l_str);

                self.b.bind_label(l_int);
                let adj = self.b.sub(lhs, self.one_raw);
                let sum = self.b.add(adj, rhs);
                self.b.mov(out, sum);
                self.b.jump(l_done);

                self.b.bind_label(l_str);
                let cat = self.b.call_helper(ACTOR_HELPER_STR_CONCAT, lhs, rhs);
                self.b.mov(out, cat);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
            }
            BinOp::Sub => {
                let diff = self.b.sub(lhs, rhs);
                Ok(self.b.add(diff, self.one_raw))
            }
            BinOp::Mul => {
                let a = self.b.sar_imm(lhs, 1);
                let b = self.b.sar_imm(rhs, 1);
                let p = self.b.mul(a, b);
                let shifted = self.b.shl_imm(p, 1);
                Ok(self.b.bit_or(shifted, self.one_raw))
            }
            BinOp::Div => Ok(self.b.call_helper(ACTOR_HELPER_INT_DIV, lhs, rhs)),
            BinOp::Mod => Ok(self.b.call_helper(ACTOR_HELPER_INT_MOD, lhs, rhs)),
            BinOp::Eq => Ok(self.b.call_helper(ACTOR_HELPER_VAL_EQ, lhs, rhs)),
            BinOp::Ne => {
                let eq = self.b.call_helper(ACTOR_HELPER_VAL_EQ, lhs, rhs);
                Ok(self
                    .b
                    .select(SelectCond::Eq, eq, self.v_true, self.v_false, self.v_true))
            }
            BinOp::Lt => Ok(self
                .b
                .select(SelectCond::Lt, lhs, rhs, self.v_true, self.v_false)),
            BinOp::Le => Ok(self
                .b
                .select(SelectCond::Lt, rhs, lhs, self.v_false, self.v_true)),
            BinOp::Gt => Ok(self
                .b
                .select(SelectCond::Lt, rhs, lhs, self.v_true, self.v_false)),
            BinOp::Ge => Ok(self
                .b
                .select(SelectCond::Lt, lhs, rhs, self.v_false, self.v_true)),
            BinOp::Shl => Ok(self.b.call_helper(ACTOR_HELPER_PUSH, lhs, rhs)),
            BinOp::And | BinOp::Or => unreachable!("short-circuited in lower_expr"),
        }
    }

    fn lower_expr(&mut self, expr: &Expr) -> Result<VReg, RubyFrontendError> {
        match expr {
            Expr::Int(n) => Ok(self.b.const_i64(RedValue::from_int(*n).0)),
            Expr::Bool(true) => Ok(self.v_true),
            Expr::Bool(false) => Ok(self.v_false),
            Expr::Nil => Ok(self.nil),
            Expr::Sym(s) => Ok(self.b.const_i64(RedValue::from_symbol(intern_symbol(s)).0)),
            Expr::Str(s) => Ok(self.emit_sym_str(s)),
            Expr::SelfRef => self
                .locals
                .get("self")
                .copied()
                .ok_or_else(|| RubyFrontendError::new("'self' used outside class method")),
            Expr::Var(name) => {
                if let Some(&v) = self.locals.get(name) {
                    Ok(v)
                } else if matches!(name.as_str(), "self_pid" | "sender_pid") {
                    self.lower_builtin_call(name, &[])
                } else if self.layout.fn_slots.contains_key(name) {
                    self.lower_call(name, &[])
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
                let fld = self
                    .b
                    .const_i64(RedValue::from_symbol(intern_symbol(name)).0);
                Ok(self.b.call_helper(ACTOR_HELPER_OBJ_GET_FIELD, self_v, fld))
            }
            Expr::Array(items) => {
                let arr = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                for item in items {
                    let iv = self.lower_expr(item)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, iv);
                }
                Ok(arr)
            }
            Expr::Hash(entries) => {
                let map = self
                    .b
                    .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
                for (k, v) in entries {
                    let kv = self.lower_expr(k)?;
                    let vv = self.lower_expr(v)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, map, kv);
                }
                Ok(map)
            }
            Expr::Unary(UnaryOp::Neg, inner) => {
                let v = self.lower_expr(inner)?;
                Ok(self.b.sub(self.two_raw, v))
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
            Expr::Call { name, args } => self.lower_call(name, args),
            Expr::NewObject { class_name, args } => {
                if args.len() > 1 {
                    return Err(RubyFrontendError::new(format!(
                        "{class_name}.new supports at most 1 initializer argument"
                    )));
                }
                let cls_v = self
                    .b
                    .const_i64(RedValue::from_symbol(intern_symbol(class_name)).0);
                let obj = self.b.call_helper(ACTOR_HELPER_OBJ_NEW, cls_v, self.zero);
                if let Some(&init_slot) = self
                    .layout
                    .class_slots
                    .get(&(class_name.clone(), "initialize".to_string()))
                {
                    let arg1 = if let Some(a) = args.first() {
                        self.lower_expr(a)?
                    } else {
                        self.nil
                    };
                    let _ = self.b.call_slot(init_slot, obj, arg1);
                }
                Ok(obj)
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => self.lower_method_call(receiver, method, args),
            Expr::If {
                cond,
                then_body,
                else_body,
            } => self.lower_if(cond, then_body, else_body),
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
                let slot_v = self.b.const_i64(slot_id as i64);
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
                let slot_v = self.b.const_i64(RedValue::from_int(slot_id as i64).0);
                Ok(self.b.call_helper(ACTOR_HELPER_TCP_LISTEN, port, slot_v))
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

    fn lower_call(&mut self, name: &str, args: &[Expr]) -> Result<VReg, RubyFrontendError> {
        if matches!(
            name,
            "spawn"
                | "send"
                | "send_after"
                | "self_pid"
                | "sender_pid"
                | "tcp_listen"
                | "tcp_local_port"
                | "tcp_write"
                | "tcp_close"
                | "crash"
                | "puts"
        ) {
            return self.lower_builtin_call(name, args);
        }

        if let Some(cls) = &self.current_class {
            if let Some(&sid) = self
                .layout
                .class_slots
                .get(&(cls.clone(), name.to_string()))
            {
                if args.len() > 1 {
                    return Err(RubyFrontendError::new(format!(
                        "{cls}#{name} supports at most 1 explicit argument"
                    )));
                }
                let self_v = *self
                    .locals
                    .get("self")
                    .ok_or_else(|| RubyFrontendError::new("missing self"))?;
                let a1 = if let Some(a) = args.first() {
                    self.lower_expr(a)?
                } else {
                    self.nil
                };
                return Ok(self.b.call_slot(sid, self_v, a1));
            }
        }

        if let Some(&sid) = self.layout.fn_slots.get(name) {
            if args.len() > 2 {
                return Err(RubyFrontendError::new(format!(
                    "function '{name}' supports at most 2 arguments"
                )));
            }
            let a0 = if let Some(a) = args.first() {
                self.lower_expr(a)?
            } else {
                self.nil
            };
            let a1 = if let Some(a) = args.get(1) {
                self.lower_expr(a)?
            } else {
                self.nil
            };
            return Ok(self.b.call_slot(sid, a0, a1));
        }

        Err(RubyFrontendError::new(format!(
            "undefined method or function '{name}'"
        )))
    }

    fn lower_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
    ) -> Result<VReg, RubyFrontendError> {
        let recv_class = self.infer_expr_class(receiver);
        let rv = self.lower_expr(receiver)?;

        match method {
            "nil?" if args.is_empty() => {
                Ok(self
                    .b
                    .select(SelectCond::Eq, rv, self.nil, self.v_true, self.v_false))
            }
            "to_s" if args.is_empty() => Ok(self.b.call_helper(ACTOR_HELPER_TO_STR, rv, self.zero)),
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
            "include?" if args.len() == 1 => {
                let needle = self.lower_expr(&args[0])?;
                Ok(self.b.call_helper(ACTOR_HELPER_STR_CONTAINS, rv, needle))
            }
            _ => {
                let slot_id = if let Some(cls) = recv_class {
                    self.layout
                        .class_slots
                        .get(&(cls, method.to_string()))
                        .copied()
                } else {
                    self.layout
                        .unique_method_slots
                        .get(method)
                        .copied()
                        .flatten()
                };
                let Some(sid) = slot_id else {
                    return Err(RubyFrontendError::new(format!(
                        "cannot resolve method '.{method}' on receiver"
                    )));
                };
                if args.len() > 1 {
                    return Err(RubyFrontendError::new(format!(
                        "method '.{method}' supports at most 1 argument"
                    )));
                }
                let a1 = if let Some(a) = args.first() {
                    self.lower_expr(a)?
                } else {
                    self.nil
                };
                Ok(self.b.call_slot(sid, rv, a1))
            }
        }
    }

    fn finish(mut self, body: &[Stmt]) -> Result<IrFunction, RubyFrontendError> {
        let last = self.lower_stmts(body)?;
        self.b.mov(self.ret_val, last);
        self.b.jump(self.ret_label);
        self.b.bind_label(self.ret_label);
        self.b.ret(self.ret_val);
        self.b
            .build()
            .map_err(|e| RubyFrontendError::new(format!("IR build error: {e:?}")))
    }
}

fn lower_function(
    layout: &SlotLayout,
    def: &FnDef,
    current_class: Option<&str>,
) -> Result<IrFunction, RubyFrontendError> {
    let mut lowerer = FnLowerer::new(layout, current_class.map(|s| s.to_string()));
    if current_class.is_some() {
        if def.params.len() > 1 {
            return Err(RubyFrontendError::new(format!(
                "class method '{}#{}' supports at most 1 parameter",
                current_class.unwrap(),
                def.name
            )));
        }
        let self_v = lowerer.b.param(0);
        lowerer.locals.insert("self".to_string(), self_v);
        if let Some(p0) = def.params.first() {
            let pv = lowerer.b.param(1);
            lowerer.locals.insert(p0.clone(), pv);
        }
    } else {
        if def.params.len() > 2 {
            return Err(RubyFrontendError::new(format!(
                "function '{}' supports at most 2 parameters",
                def.name
            )));
        }
        for (idx, p) in def.params.iter().enumerate() {
            let pv = lowerer.b.param(idx as u8);
            lowerer.locals.insert(p.clone(), pv);
        }
    }
    lowerer.finish(&def.body)
}

#[derive(Clone, Debug)]
pub struct LoadedRubyProgram {
    pub entry_slot: SlotId,
    pub slot_names: Vec<String>,
    pub cold_compiled: usize,
    pub warm_hits: usize,
}

/// Parses `.rb` source, checks `red.dust` cache via `SlotKey` (including deterministic
/// symbol-ID salt), and compiles/paints only missing or stale slots into `sys`.
pub fn load_ruby_program(
    sys: &ActorSystem,
    source: &str,
    quality: CoatQuality,
) -> Result<LoadedRubyProgram, RubyFrontendError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(tokens);
    let prog = parser.parse_program()?;
    let salt = compute_program_salt(&prog);
    let layout = build_slot_layout(&prog)?;

    let mut slot_defs: Vec<(SlotId, &str, Option<&FnDef>, Option<&str>)> =
        Vec::with_capacity(layout.slot_names.len());
    let mut sid = 0u32;
    for c in &prog.classes {
        for m in &c.methods {
            slot_defs.push((
                sid,
                &layout.slot_names[sid as usize],
                Some(m),
                Some(&c.name),
            ));
            sid += 1;
        }
    }
    for f in &prog.functions {
        slot_defs.push((sid, &layout.slot_names[sid as usize], Some(f), None));
        sid += 1;
    }
    if !prog.top_level.is_empty() {
        slot_defs.push((sid, &layout.slot_names[sid as usize], None, None));
    }

    let mut cold_compiled = 0usize;
    let mut warm_hits = 0usize;

    for (slot_id, slot_name, maybe_def, maybe_class) in slot_defs {
        let mut key_bytes = Vec::with_capacity(source.len() + salt.len() + 16);
        key_bytes.extend_from_slice(source.as_bytes());
        key_bytes.extend_from_slice(&salt);
        let ns = format!("ruby_standalone::{slot_name}");
        let key = SlotKey::from_parts(&ns, &key_bytes, 1);

        if sys.matches_active_key(slot_id, key) && sys.quality(slot_id) >= quality {
            warm_hits += 1;
            continue;
        }

        let ir = match maybe_def {
            Some(def) => lower_function(&layout, def, maybe_class)?,
            None => {
                let mut lowerer = FnLowerer::new(&layout, None);
                let _ = lowerer.b.param(0);
                let _ = lowerer.b.param(1);
                lowerer.finish(&prog.top_level)?
            }
        };

        sys.paint_actor_ir(slot_id, key, quality, &ir)
            .map_err(|e| RubyFrontendError::new(format!("paint failed for {slot_name}: {e}")))?;
        cold_compiled += 1;
    }

    Ok(LoadedRubyProgram {
        entry_slot: layout.entry_slot,
        slot_names: layout.slot_names,
        cold_compiled,
        warm_hits,
    })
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
    if !sys.wait_idle(timeout) {
        return Err(RubyFrontendError::new(
            "timed out waiting for Ruby actors to finish",
        ));
    }
    sys.actor_detached_state(pid)
        .ok_or_else(|| RubyFrontendError::new("main actor state missing"))
}
