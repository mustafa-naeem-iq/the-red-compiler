use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::actor::{
    ActorId, ActorStatus, ActorSystem, DispatchTarget, ExitReason, SlotDebugInfo,
    ACTOR_HELPER_ARR_EXTEND, ACTOR_HELPER_ARR_GET, ACTOR_HELPER_ARR_JOIN, ACTOR_HELPER_ARR_NEW,
    ACTOR_HELPER_ARR_PUSH, ACTOR_HELPER_ARR_SET, ACTOR_HELPER_ARR_SLICE, ACTOR_HELPER_BIT_SHL,
    ACTOR_HELPER_BIT_SHR, ACTOR_HELPER_BLOCK_CURRENT, ACTOR_HELPER_BLOCK_POP,
    ACTOR_HELPER_BLOCK_PUSH, ACTOR_HELPER_CLOSURE_CALL, ACTOR_HELPER_CLOSURE_ENV_GET,
    ACTOR_HELPER_CLOSURE_NEW, ACTOR_HELPER_CORO_SUSPEND, ACTOR_HELPER_CORO_TAKE_FRAME,
    ACTOR_HELPER_CRASH, ACTOR_HELPER_DYNAMIC_RESPOND_TO, ACTOR_HELPER_DYNAMIC_SEND,
    ACTOR_HELPER_EMPTY, ACTOR_HELPER_FLOAT_FROM_BITS, ACTOR_HELPER_FRAME_POP,
    ACTOR_HELPER_FRAME_PUSH, ACTOR_HELPER_HAS_EXC, ACTOR_HELPER_HAS_KEY,
    ACTOR_HELPER_HTTP_PARSE_REQUEST, ACTOR_HELPER_HTTP_PARSE_STREAM, ACTOR_HELPER_INCLUDE,
    ACTOR_HELPER_INDEX_GET, ACTOR_HELPER_INDEX_SET, ACTOR_HELPER_INT_MOD, ACTOR_HELPER_IS_A,
    ACTOR_HELPER_LEN, ACTOR_HELPER_LINK, ACTOR_HELPER_MAP_CLEAR, ACTOR_HELPER_MAP_DELETE,
    ACTOR_HELPER_MAP_ENTRY_KEY, ACTOR_HELPER_MAP_ENTRY_VAL, ACTOR_HELPER_MAP_GET,
    ACTOR_HELPER_MAP_KEYS, ACTOR_HELPER_MAP_MERGE, ACTOR_HELPER_MAP_NEW,
    ACTOR_HELPER_MAP_NEW_DEFAULT, ACTOR_HELPER_MAP_SET, ACTOR_HELPER_MAP_VALUES,
    ACTOR_HELPER_MONITOR, ACTOR_HELPER_NIF_CALL_ASYNC, ACTOR_HELPER_NIF_CALL_SYNC,
    ACTOR_HELPER_NODES, ACTOR_HELPER_NODE_CONNECT, ACTOR_HELPER_NODE_SELF,
    ACTOR_HELPER_OBJ_GET_FIELD, ACTOR_HELPER_OBJ_GET_SLOT, ACTOR_HELPER_OBJ_IVAR_DEFINED,
    ACTOR_HELPER_OBJ_NEW, ACTOR_HELPER_OBJ_NEW_SIZED, ACTOR_HELPER_OBJ_SET_FIELD,
    ACTOR_HELPER_OBJ_SET_SLOT, ACTOR_HELPER_POP_ARG, ACTOR_HELPER_PORT_CALL,
    ACTOR_HELPER_PORT_CALL_ASYNC, ACTOR_HELPER_PUSH, ACTOR_HELPER_PUSH_ARG,
    ACTOR_HELPER_PUSH_ARGS_ARRAY, ACTOR_HELPER_PUTS, ACTOR_HELPER_RAISE, ACTOR_HELPER_RANGE_BOUNDS,
    ACTOR_HELPER_RANGE_NEW, ACTOR_HELPER_RANGE_NEW_EXCL, ACTOR_HELPER_RANGE_TO_A,
    ACTOR_HELPER_RECV_TRY, ACTOR_HELPER_REGEX_GSUB, ACTOR_HELPER_REGEX_MATCH,
    ACTOR_HELPER_REGEX_MATCH_BOOL, ACTOR_HELPER_REGEX_MATCH_INDEX, ACTOR_HELPER_REGEX_NEW,
    ACTOR_HELPER_REGEX_QUOTE, ACTOR_HELPER_REGEX_SCAN, ACTOR_HELPER_REGEX_SOURCE,
    ACTOR_HELPER_REGEX_SUB, ACTOR_HELPER_REGISTER, ACTOR_HELPER_RESCUE_ENTER,
    ACTOR_HELPER_RESCUE_EXIT, ACTOR_HELPER_RUBY_ADD, ACTOR_HELPER_RUBY_CLASS,
    ACTOR_HELPER_RUBY_DIV, ACTOR_HELPER_RUBY_LT, ACTOR_HELPER_RUBY_MUL, ACTOR_HELPER_RUBY_SUB,
    ACTOR_HELPER_SELF_PID, ACTOR_HELPER_SEND, ACTOR_HELPER_SEND_AFTER,
    ACTOR_HELPER_SPAWN, ACTOR_HELPER_SPAWN_SUPERVISED, ACTOR_HELPER_STR_ENDS_WITH,
    ACTOR_HELPER_STR_FREEZE, ACTOR_HELPER_STR_FROM_SYM, ACTOR_HELPER_STR_LJUST,
    ACTOR_HELPER_STR_SPLIT, ACTOR_HELPER_STR_STARTS_WITH, ACTOR_HELPER_STR_STRIP,
    ACTOR_HELPER_TAKE_EXC, ACTOR_HELPER_TCP_CLOSE, ACTOR_HELPER_TCP_CONNECT,
    ACTOR_HELPER_TCP_LISTEN, ACTOR_HELPER_TCP_LOCAL_PORT, ACTOR_HELPER_TCP_WRITE,
    ACTOR_HELPER_TLS_LISTEN, ACTOR_HELPER_TO_F, ACTOR_HELPER_TO_I, ACTOR_HELPER_TO_STR,
    ACTOR_HELPER_TRAP_EXIT, ACTOR_HELPER_TYPE_OF, ACTOR_HELPER_VAL_EQ, ACTOR_HELPER_WHEREIS,
    ACTOR_HELPER_WHEREIS_REMOTE,
};
use crate::diagnostics::{Diagnostic, SourceMap, SourceSpan};
use crate::hash::{SlotId, SlotKey};
use crate::ir::{Inst, IrBuilder, IrFunction, LabelId, SelectCond, VReg};
use crate::pkg::{link_and_load_pkg, IrRelocation, PkgFunction, RedPkg, RelocKind};
use crate::slab::{
    CoatQuality, ManifestDispatchEntry, ManifestFileEntry, ManifestSlotDebugEntry, SlabManifest,
};
use crate::value::{
    intern_shape, intern_symbol, register_class_ancestors, register_class_shape,
    restore_manifest_runtime_state, snapshot_class_ancestors_named, snapshot_shapes,
    snapshot_symbols, symbol_name, DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE,
    RED_TYPE_OBJECT, RED_TYPE_RANGE, RED_TYPE_REGEX, RED_UNDEF,
};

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
    Float(f64),
    Str(String),
    Regex(String, String),
    Sym(String),
    Ident(String),
    Const(String),
    Ivar(String),
    KwDef,
    KwClass,
    KwModule,
    KwInclude,
    KwEnd,
    KwDo,
    KwIf,
    KwElsif,
    KwElse,
    KwUnless,
    KwWhile,
    KwCase,
    KwWhen,
    KwBreak,
    KwNext,
    KwBegin,
    KwRescue,
    KwEnsure,
    KwRaise,
    KwReturn,
    KwYield,
    KwSuper,
    KwThen,
    KwTrue,
    KwFalse,
    KwNil,
    KwSelf,
    KwAnd,
    KwOr,
    KwNot,
    KwDefined,
    Colon,
    ColonColon,
    Question,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    EqEq,
    EqTilde,
    BangTilde,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    OrOrEq,
    AndAndEq,
    Amp,
    AmpDot,
    Pipe,
    Caret,
    Tilde,
    Bang,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    Shl,
    Shr,
    FatArrow,
    ThinArrow,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Dot,
    DotDot,
    DotDotDot,
    Newline,
    Eof,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
    len: usize,
}

#[inline]
fn byte_col(bytes: &[u8], pos: usize) -> usize {
    let mut j = pos.min(bytes.len());
    while j > 0 && bytes[j - 1] != b'\n' {
        j -= 1;
    }
    pos.saturating_sub(j) + 1
}

impl TokenKind {
    fn keyword_str(&self) -> Option<&'static str> {
        Some(match self {
            Self::KwDef => "def",
            Self::KwClass => "class",
            Self::KwModule => "module",
            Self::KwInclude => "include",
            Self::KwEnd => "end",
            Self::KwDo => "do",
            Self::KwIf => "if",
            Self::KwElsif => "elsif",
            Self::KwElse => "else",
            Self::KwUnless => "unless",
            Self::KwWhile => "while",
            Self::KwCase => "case",
            Self::KwWhen => "when",
            Self::KwBreak => "break",
            Self::KwNext => "next",
            Self::KwBegin => "begin",
            Self::KwRescue => "rescue",
            Self::KwEnsure => "ensure",
            Self::KwRaise => "raise",
            Self::KwReturn => "return",
            Self::KwYield => "yield",
            Self::KwSuper => "super",
            Self::KwThen => "then",
            Self::KwTrue => "true",
            Self::KwFalse => "false",
            Self::KwNil => "nil",
            Self::KwSelf => "self",
            Self::KwAnd => "and",
            Self::KwOr => "or",
            Self::KwNot => "not",
            Self::KwDefined => "defined?",
            _ => return None,
        })
    }
}

fn tokenize(source: &str) -> Result<Vec<Token>, RubyFrontendError> {
    let mut tokens = Vec::new();
    tokenize_into(source, 1, &mut tokens)?;
    let end_line = tokens.last().map(|t| t.line).unwrap_or(1);
    tokens.push(Token {
        kind: TokenKind::Eof,
        line: end_line, col: 0, len: 1
    });
    Ok(tokens)
}

fn tokenize_into(
    source: &str,
    start_line_num: usize,
    tokens: &mut Vec<Token>,
) -> Result<(), RubyFrontendError> {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    let mut line = start_line_num;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut last_word_end = usize::MAX;
    let base_len = tokens.len();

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
                    | TokenKind::EqTilde
                    | TokenKind::BangTilde
                    | TokenKind::NotEq
                    | TokenKind::Lt
                    | TokenKind::Le
                    | TokenKind::Gt
                    | TokenKind::Ge
                    | TokenKind::AndAnd
                    | TokenKind::OrOr
                    | TokenKind::OrOrEq
                    | TokenKind::AndAndEq
                    | TokenKind::Amp
                    | TokenKind::Pipe
                    | TokenKind::Caret
                    | TokenKind::Tilde
                    | TokenKind::Eq
                    | TokenKind::PlusEq
                    | TokenKind::MinusEq
                    | TokenKind::StarEq
                    | TokenKind::SlashEq
                    | TokenKind::PercentEq
                    | TokenKind::Shl
                    | TokenKind::Shr
                    | TokenKind::FatArrow
                    | TokenKind::ThinArrow
                    | TokenKind::Colon
                    | TokenKind::Question
                    | TokenKind::Comma
                    | TokenKind::Dot
                    | TokenKind::AmpDot
                    | TokenKind::DotDot
                    | TokenKind::DotDotDot
                    | TokenKind::LParen
                    | TokenKind::LBracket
                    | TokenKind::LBrace
                    | TokenKind::StarStar
            )
        )
    };

    let prev_allows_regex = |toks: &[Token]| -> bool {
        if toks.len() == base_len {
            return true;
        }
        !matches!(
            toks.last().map(|t| &t.kind),
            Some(
                TokenKind::Int(_)
                    | TokenKind::Float(_)
                    | TokenKind::Str(_)
                    | TokenKind::Regex(_, _)
                    | TokenKind::Sym(_)
                    | TokenKind::Ident(_)
                    | TokenKind::Const(_)
                    | TokenKind::Ivar(_)
                    | TokenKind::KwTrue
                    | TokenKind::KwFalse
                    | TokenKind::KwNil
                    | TokenKind::KwSelf
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
            )
        )
    };

    struct PendingHeredoc {
        ident: String,
        strip_indent: bool,
        allow_indented_end: bool,
        interpolate: bool,
        start_line: usize,
        tok_idx: usize,
    }
    let mut pending_heredocs: Vec<PendingHeredoc> = Vec::new();

    let consume_heredocs = |source: &str,
                            bytes: &[u8],
                            i: &mut usize,
                            line: &mut usize,
                            tokens: &mut Vec<Token>,
                            pending: &mut Vec<PendingHeredoc>|
     -> Result<(), RubyFrontendError> {
        let queue = core::mem::take(pending);
        let mut idx_shift: usize = 0;
        for hd in queue {
            let mut raw_lines: Vec<String> = Vec::new();
            let mut closed = false;
            while *i < bytes.len() {
                let line_start = *i;
                while *i < bytes.len() && bytes[*i] != b'\n' {
                    *i += 1;
                }
                let mut content = &source[line_start..*i];
                if let Some(stripped) = content.strip_suffix('\r') {
                    content = stripped;
                }
                if *i < bytes.len() && bytes[*i] == b'\n' {
                    *i += 1;
                    *line += 1;
                }
                let is_end = if hd.allow_indented_end || hd.strip_indent {
                    content.trim() == hd.ident
                } else {
                    content == hd.ident
                };
                if is_end {
                    closed = true;
                    break;
                }
                raw_lines.push(content.to_string());
            }
            if !closed {
                return Err(RubyFrontendError::new(format!(
                    "line {}: unterminated heredoc '{}'",
                    hd.start_line, hd.ident
                )));
            }
            let min_indent = if hd.strip_indent {
                raw_lines
                    .iter()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| l.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
                    .min()
                    .unwrap_or(0)
            } else {
                0
            };
            let mut body = String::new();
            for l in &raw_lines {
                if hd.strip_indent && min_indent > 0 {
                    let drop_n = min_indent.min(
                        l.bytes()
                            .take_while(|&b| b == b' ' || b == b'\t')
                            .count(),
                    );
                    body.push_str(&l[drop_n..]);
                } else {
                    body.push_str(l);
                }
                body.push('\n');
            }
            let replacement = if hd.interpolate {
                let mut rep_toks = Vec::new();
                let mut lit = String::new();
                let mut interp_pieces = 0usize;
                let bb = body.as_bytes();
                let mut j = 0usize;
                while j < bb.len() {
                    if bb[j] == b'#' && j + 1 < bb.len() && bb[j + 1] == b'{' {
                        if interp_pieces == 0 {
                            rep_toks.push(Token {
                                kind: TokenKind::LParen,
                                line: hd.start_line, col: 0, len: 1
                            });
                            if !lit.is_empty() {
                                rep_toks.push(Token {
                                    kind: TokenKind::Str(core::mem::take(&mut lit)),
                                    line: hd.start_line, col: 0, len: 1
                                });
                                rep_toks.push(Token {
                                    kind: TokenKind::Plus,
                                    line: hd.start_line, col: 0, len: 1
                                });
                            }
                        } else {
                            rep_toks.push(Token {
                                kind: TokenKind::Plus,
                                line: hd.start_line, col: 0, len: 1
                            });
                            if !lit.is_empty() {
                                rep_toks.push(Token {
                                    kind: TokenKind::Str(core::mem::take(&mut lit)),
                                    line: hd.start_line, col: 0, len: 1
                                });
                                rep_toks.push(Token {
                                    kind: TokenKind::Plus,
                                    line: hd.start_line, col: 0, len: 1
                                });
                            }
                        }
                        j += 2;
                        let es = j;
                        let mut depth = 1usize;
                        let mut iq: Option<u8> = None;
                        while j < bb.len() && depth > 0 {
                            let cb = bb[j];
                            if let Some(q) = iq {
                                if cb == b'\\' && j + 1 < bb.len() {
                                    j += 2;
                                    continue;
                                }
                                if cb == q {
                                    iq = None;
                                }
                            } else if cb == b'"' || cb == b'\'' {
                                iq = Some(cb);
                            } else if cb == b'{' {
                                depth += 1;
                            } else if cb == b'}' {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            j += 1;
                        }
                        if depth != 0 {
                            return Err(RubyFrontendError::new(format!(
                                "line {}: unterminated interpolation in heredoc",
                                hd.start_line
                            )));
                        }
                        let expr_src = &body[es..j];
                        j += 1;
                        rep_toks.push(Token {
                            kind: TokenKind::LParen,
                            line: hd.start_line, col: 0, len: 1
                        });
                        tokenize_into(expr_src, hd.start_line, &mut rep_toks)?;
                        rep_toks.push(Token {
                            kind: TokenKind::RParen,
                            line: hd.start_line, col: 0, len: 1
                        });
                        rep_toks.push(Token {
                            kind: TokenKind::Dot,
                            line: hd.start_line, col: 0, len: 1
                        });
                        rep_toks.push(Token {
                            kind: TokenKind::Ident("to_s".to_string()),
                            line: hd.start_line, col: 0, len: 1
                        });
                        interp_pieces += 1;
                        continue;
                    }
                    if bb[j] == b'\\' && j + 1 < bb.len() {
                        match bb[j + 1] {
                            b'n' => {
                                lit.push('\n');
                                j += 2;
                                continue;
                            }
                            b't' => {
                                lit.push('\t');
                                j += 2;
                                continue;
                            }
                            b'r' => {
                                lit.push('\r');
                                j += 2;
                                continue;
                            }
                            b'\\' => {
                                lit.push('\\');
                                j += 2;
                                continue;
                            }
                            b'#' => {
                                lit.push('#');
                                j += 2;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let ch = body[j..].chars().next().unwrap();
                    lit.push(ch);
                    j += ch.len_utf8();
                }
                if interp_pieces == 0 {
                    vec![Token {
                        kind: TokenKind::Str(lit),
                        line: hd.start_line, col: 0, len: 1
                    }]
                } else {
                    if !lit.is_empty() {
                        rep_toks.push(Token {
                            kind: TokenKind::Plus,
                            line: hd.start_line, col: 0, len: 1
                        });
                        rep_toks.push(Token {
                            kind: TokenKind::Str(lit),
                            line: hd.start_line, col: 0, len: 1
                        });
                    }
                    rep_toks.push(Token {
                        kind: TokenKind::RParen,
                        line: hd.start_line, col: 0, len: 1
                    });
                    rep_toks
                }
            } else {
                vec![Token {
                    kind: TokenKind::Str(body),
                    line: hd.start_line, col: 0, len: 1
                }]
            };
            let target_idx = hd.tok_idx + idx_shift;
            let added = replacement.len();
            tokens.splice(target_idx..=target_idx, replacement);
            idx_shift += added.saturating_sub(1);
        }
        Ok(())
    };

    while i < bytes.len() {
        let iter_start = i;
        let iter_tok_len = tokens.len();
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
                if paren_depth == 0 && bracket_depth == 0 && !is_continuation_prev(&tokens) {
                    if tokens.len() > base_len
                        && !matches!(tokens.last().map(|t| &t.kind), Some(TokenKind::Newline))
                    {
                        tokens.push(Token {
                            kind: TokenKind::Newline,
                            line, col: 0, len: 1
                        });
                    }
                }
                i += 1;
                if b == b'\n' && !pending_heredocs.is_empty() {
                    consume_heredocs(source, bytes, &mut i, &mut line, tokens, &mut pending_heredocs)?;
                }
            }
            b'(' => {
                paren_depth += 1;
                tokens.push(Token {
                    kind: TokenKind::LParen,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                tokens.push(Token {
                    kind: TokenKind::RParen,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                tokens.push(Token {
                    kind: TokenKind::LBracket,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                tokens.push(Token {
                    kind: TokenKind::RBracket,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'{' => {
                tokens.push(Token {
                    kind: TokenKind::LBrace,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'}' => {
                let _ = &mut brace_depth;
                tokens.push(Token {
                    kind: TokenKind::RBrace,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b',' => {
                tokens.push(Token {
                    kind: TokenKind::Comma,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'.' => {
                if i + 2 < bytes.len() && bytes[i + 1] == b'.' && bytes[i + 2] == b'.' {
                    tokens.push(Token {
                        kind: TokenKind::DotDotDot,
                        line, col: 0, len: 1
                    });
                    i += 3;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'.' {
                    tokens.push(Token {
                        kind: TokenKind::DotDot,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Dot,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'"' | b'\'' => {
                let quote = b;
                let start_line = line;
                i += 1;
                let mut lit = String::new();
                let mut closed = false;
                let mut interp_pieces = 0usize;
                let push_str = |toks: &mut Vec<Token>, text: String, ln: usize| {
                    toks.push(Token {
                        kind: TokenKind::Str(text),
                        line: ln, col: 0, len: 1
                    });
                };

                while i < bytes.len() {
                    let c = bytes[i];
                    if c == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if quote == b'"' && c == b'#' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                        let expr_line = line;
                        if interp_pieces == 0 {
                            tokens.push(Token {
                                kind: TokenKind::LParen,
                                line: start_line, col: 0, len: 1
                            });
                            if !lit.is_empty() {
                                push_str(tokens, core::mem::take(&mut lit), start_line);
                                tokens.push(Token {
                                    kind: TokenKind::Plus,
                                    line: expr_line, col: 0, len: 1
                                });
                            }
                        } else {
                            tokens.push(Token {
                                kind: TokenKind::Plus,
                                line: expr_line, col: 0, len: 1
                            });
                            if !lit.is_empty() {
                                push_str(tokens, core::mem::take(&mut lit), expr_line);
                                tokens.push(Token {
                                    kind: TokenKind::Plus,
                                    line: expr_line, col: 0, len: 1
                                });
                            }
                        }
                        i += 2;
                        let expr_start = i;
                        let mut depth = 1usize;
                        let mut inner_quote: Option<u8> = None;
                        while i < bytes.len() && depth > 0 {
                            let ch_b = bytes[i];
                            if let Some(iq) = inner_quote {
                                if ch_b == b'\\' && i + 1 < bytes.len() {
                                    i += 2;
                                    continue;
                                }
                                if ch_b == iq {
                                    inner_quote = None;
                                }
                            } else if ch_b == b'"' || ch_b == b'\'' {
                                inner_quote = Some(ch_b);
                            } else if ch_b == b'{' {
                                depth += 1;
                            } else if ch_b == b'}' {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            let ch = source[i..].chars().next().unwrap();
                            if ch == '\n' {
                                line += 1;
                            }
                            i += ch.len_utf8();
                        }
                        if depth != 0 {
                            return Err(RubyFrontendError::new(format!(
                                "line {expr_line}: unterminated string interpolation"
                            )));
                        }
                        let expr_src = &source[expr_start..i];
                        i += 1; // consume '}'
                        tokens.push(Token {
                            kind: TokenKind::LParen,
                            line: expr_line, col: 0, len: 1
                        });
                        tokenize_into(expr_src, expr_line, tokens)?;
                        tokens.push(Token {
                            kind: TokenKind::RParen,
                            line: expr_line, col: 0, len: 1
                        });
                        tokens.push(Token {
                            kind: TokenKind::Dot,
                            line: expr_line, col: 0, len: 1
                        });
                        tokens.push(Token {
                            kind: TokenKind::Ident("to_s".to_string()),
                            line: expr_line, col: 0, len: 1
                        });
                        interp_pieces += 1;
                        continue;
                    }
                    if quote == b'"' && c == b'\\' {
                        i += 1;
                        if i >= bytes.len() {
                            return Err(RubyFrontendError::new(format!(
                                "line {start_line}: unterminated string escape"
                            )));
                        }
                        match bytes[i] {
                            b'n' => lit.push('\n'),
                            b'r' => lit.push('\r'),
                            b't' => lit.push('\t'),
                            b'\\' => lit.push('\\'),
                            b'"' => lit.push('"'),
                            b'\'' => lit.push('\''),
                            b'0' => lit.push('\0'),
                            other => lit.push(other as char),
                        }
                        i += 1;
                    } else if quote == b'\'' && c == b'\\' && i + 1 < bytes.len() {
                        let next = bytes[i + 1];
                        if next == b'\'' || next == b'\\' {
                            lit.push(next as char);
                            i += 2;
                        } else {
                            lit.push('\\');
                            i += 1;
                        }
                    } else {
                        let ch = source[i..].chars().next().unwrap();
                        if ch == '\n' {
                            line += 1;
                        }
                        lit.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if !closed {
                    return Err(RubyFrontendError::new(format!(
                        "line {start_line}: unterminated string literal"
                    )));
                }
                if interp_pieces == 0 {
                    push_str(tokens, lit, start_line);
                } else {
                    if !lit.is_empty() {
                        tokens.push(Token {
                            kind: TokenKind::Plus,
                            line: start_line, col: 0, len: 1
                        });
                        push_str(tokens, lit, start_line);
                    }
                    tokens.push(Token {
                        kind: TokenKind::RParen,
                        line: start_line, col: 0, len: 1
                    });
                }
            }
            b':' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                    i += 2;
                    tokens.push(Token {
                        kind: TokenKind::ColonColon,
                        line, col: 0, len: 1
                    });
                    continue;
                }
                let next_is_sym_start = i + 1 < bytes.len()
                    && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_');
                if i == last_word_end || !next_is_sym_start {
                    i += 1;
                    tokens.push(Token {
                        kind: TokenKind::Colon,
                        line, col: 0, len: 1
                    });
                } else {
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
                        line, col: 0, len: 1
                    });
                }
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
                    line, col: 0, len: 1
                });
            }
            b'0'..=b'9' => {
                let start = i;
                let mut digits = String::new();
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    if bytes[i] != b'_' {
                        digits.push(bytes[i] as char);
                    }
                    i += 1;
                }
                if i == start || digits.is_empty() {
                    return Err(RubyFrontendError::new(format!("line {line}: bad integer")));
                }
                if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                    digits.push('.');
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                        if bytes[i] != b'_' {
                            digits.push(bytes[i] as char);
                        }
                        i += 1;
                    }
                    let f: f64 = digits.parse().map_err(|_| {
                        RubyFrontendError::new(format!("line {line}: invalid float '{digits}'"))
                    })?;
                    tokens.push(Token {
                        kind: TokenKind::Float(f),
                        line, col: 0, len: 1
                    });
                } else {
                    let val: i64 = digits.parse().map_err(|_| {
                        RubyFrontendError::new(format!("line {line}: integer overflow"))
                    })?;
                    tokens.push(Token {
                        kind: TokenKind::Int(val),
                        line, col: 0, len: 1
                    });
                }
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
                last_word_end = i;
                let word = String::from_utf8_lossy(&bytes[start..i]).into_owned();
                let kind = match word.as_str() {
                    "def" => TokenKind::KwDef,
                    "class" => TokenKind::KwClass,
                    "module" => TokenKind::KwModule,
                    "include" => TokenKind::KwInclude,
                    "end" => TokenKind::KwEnd,
                    "do" => TokenKind::KwDo,
                    "if" => TokenKind::KwIf,
                    "elsif" => TokenKind::KwElsif,
                    "else" => TokenKind::KwElse,
                    "unless" => TokenKind::KwUnless,
                    "while" => TokenKind::KwWhile,
                    "case" => TokenKind::KwCase,
                    "when" => TokenKind::KwWhen,
                    "break" => TokenKind::KwBreak,
                    "next" => TokenKind::KwNext,
                    "begin" => TokenKind::KwBegin,
                    "rescue" => TokenKind::KwRescue,
                    "ensure" => TokenKind::KwEnsure,
                    "raise" => TokenKind::KwRaise,
                    "return" => TokenKind::KwReturn,
                    "yield" => TokenKind::KwYield,
                    "super" => TokenKind::KwSuper,
                    "then" => TokenKind::KwThen,
                    "true" => TokenKind::KwTrue,
                    "false" => TokenKind::KwFalse,
                    "nil" => TokenKind::KwNil,
                    "self" => TokenKind::KwSelf,
                    "and" => TokenKind::KwAnd,
                    "or" => TokenKind::KwOr,
                    "not" => TokenKind::KwNot,
                    "defined?" => TokenKind::KwDefined,
                    _ if is_upper => TokenKind::Const(word),
                    _ => TokenKind::Ident(word),
                };
                tokens.push(Token { kind, line, col: 0, len: 1 });
            }
            b'+' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::PlusEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Plus,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'-' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::ThinArrow,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::MinusEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Minus,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'*' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::StarEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    tokens.push(Token {
                        kind: TokenKind::StarStar,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Star,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'/' => {
                if prev_allows_regex(tokens) {
                    let start_line = line;
                    i += 1;
                    let mut pat = String::new();
                    let mut in_class = false;
                    let mut closed = false;
                    let mut interp_pieces = 0usize;
                    while i < bytes.len() {
                        let ch = source[i..].chars().next().unwrap();
                        if ch == '\\' && i + 1 < bytes.len() {
                            let next_ch = source[i + 1..].chars().next().unwrap();
                            if next_ch == '/' {
                                pat.push('/');
                            } else {
                                pat.push('\\');
                                pat.push(next_ch);
                            }
                            if next_ch == '\n' {
                                line += 1;
                            }
                            i += 1 + next_ch.len_utf8();
                            continue;
                        }
                        if ch == '#' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                            let expr_line = line;
                            if interp_pieces == 0 {
                                tokens.push(Token {
                                    kind: TokenKind::Const("Regexp".to_string()),
                                    line: start_line, col: 0, len: 1
                                });
                                tokens.push(Token {
                                    kind: TokenKind::Dot,
                                    line: start_line, col: 0, len: 1
                                });
                                tokens.push(Token {
                                    kind: TokenKind::Ident("new".to_string()),
                                    line: start_line, col: 0, len: 1
                                });
                                tokens.push(Token {
                                    kind: TokenKind::LParen,
                                    line: start_line, col: 0, len: 1
                                });
                                tokens.push(Token {
                                    kind: TokenKind::LParen,
                                    line: start_line, col: 0, len: 1
                                });
                                if !pat.is_empty() {
                                    tokens.push(Token {
                                        kind: TokenKind::Str(core::mem::take(&mut pat)),
                                        line: expr_line, col: 0, len: 1
                                    });
                                    tokens.push(Token {
                                        kind: TokenKind::Plus,
                                        line: expr_line, col: 0, len: 1
                                    });
                                }
                            } else {
                                tokens.push(Token {
                                    kind: TokenKind::Plus,
                                    line: expr_line, col: 0, len: 1
                                });
                                if !pat.is_empty() {
                                    tokens.push(Token {
                                        kind: TokenKind::Str(core::mem::take(&mut pat)),
                                        line: expr_line, col: 0, len: 1
                                    });
                                    tokens.push(Token {
                                        kind: TokenKind::Plus,
                                        line: expr_line, col: 0, len: 1
                                    });
                                }
                            }
                            i += 2;
                            let expr_start = i;
                            let mut depth = 1usize;
                            let mut inner_quote: Option<u8> = None;
                            while i < bytes.len() && depth > 0 {
                                let ch_b = bytes[i];
                                if let Some(iq) = inner_quote {
                                    if ch_b == b'\\' && i + 1 < bytes.len() {
                                        i += 2;
                                        continue;
                                    }
                                    if ch_b == iq {
                                        inner_quote = None;
                                    }
                                } else if ch_b == b'"' || ch_b == b'\'' {
                                    inner_quote = Some(ch_b);
                                } else if ch_b == b'{' {
                                    depth += 1;
                                } else if ch_b == b'}' {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                let c2 = source[i..].chars().next().unwrap();
                                if c2 == '\n' {
                                    line += 1;
                                }
                                i += c2.len_utf8();
                            }
                            if depth != 0 {
                                return Err(RubyFrontendError::new(format!(
                                    "line {expr_line}: unterminated regex interpolation"
                                )));
                            }
                            let expr_src = &source[expr_start..i];
                            i += 1; // consume '}'
                            tokens.push(Token {
                                kind: TokenKind::LParen,
                                line: expr_line, col: 0, len: 1
                            });
                            tokenize_into(expr_src, expr_line, tokens)?;
                            tokens.push(Token {
                                kind: TokenKind::RParen,
                                line: expr_line, col: 0, len: 1
                            });
                            tokens.push(Token {
                                kind: TokenKind::Dot,
                                line: expr_line, col: 0, len: 1
                            });
                            tokens.push(Token {
                                kind: TokenKind::Ident("to_s".to_string()),
                                line: expr_line, col: 0, len: 1
                            });
                            interp_pieces += 1;
                            continue;
                        }
                        if ch == '[' && !in_class {
                            in_class = true;
                            pat.push(ch);
                            i += 1;
                            continue;
                        }
                        if ch == ']' && in_class {
                            in_class = false;
                            pat.push(ch);
                            i += 1;
                            continue;
                        }
                        if ch == '/' && !in_class {
                            i += 1;
                            closed = true;
                            break;
                        }
                        if ch == '\n' {
                            line += 1;
                        }
                        pat.push(ch);
                        i += ch.len_utf8();
                    }
                    if !closed {
                        return Err(RubyFrontendError::new(format!(
                            "line {start_line}: unterminated regex literal"
                        )));
                    }
                    let mut flags = String::new();
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        flags.push(bytes[i] as char);
                        i += 1;
                    }
                    if interp_pieces == 0 {
                        tokens.push(Token {
                            kind: TokenKind::Regex(pat, flags),
                            line: start_line, col: 0, len: 1
                        });
                    } else {
                        if !pat.is_empty() {
                            tokens.push(Token {
                                kind: TokenKind::Plus,
                                line: start_line, col: 0, len: 1
                            });
                            tokens.push(Token {
                                kind: TokenKind::Str(pat),
                                line: start_line, col: 0, len: 1
                            });
                        }
                        tokens.push(Token {
                            kind: TokenKind::RParen,
                            line: start_line, col: 0, len: 1
                        });
                        tokens.push(Token {
                            kind: TokenKind::Comma,
                            line: start_line, col: 0, len: 1
                        });
                        tokens.push(Token {
                            kind: TokenKind::Str(flags),
                            line: start_line, col: 0, len: 1
                        });
                        tokens.push(Token {
                            kind: TokenKind::RParen,
                            line: start_line, col: 0, len: 1
                        });
                    }
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::SlashEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Slash,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'%' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::PercentEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Percent,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::EqEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::FatArrow,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'~' {
                    tokens.push(Token {
                        kind: TokenKind::EqTilde,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Eq,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::NotEq,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'~' {
                    tokens.push(Token {
                        kind: TokenKind::BangTilde,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Bang,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::Le,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'<' {
                    let mut parsed_hd = None;
                    let is_squiggly = i + 2 < bytes.len() && bytes[i + 2] == b'~';
                    if (prev_allows_regex(tokens) || is_squiggly) && i + 2 < bytes.len() {
                        let mut p = i + 2;
                        let mut strip_indent = false;
                        let mut allow_indented_end = false;
                        if bytes[p] == b'~' {
                            strip_indent = true;
                            allow_indented_end = true;
                            p += 1;
                        } else if bytes[p] == b'-' {
                            allow_indented_end = true;
                            p += 1;
                        }
                        if p < bytes.len() {
                            let (interpolate, quote) = if bytes[p] == b'\'' {
                                p += 1;
                                (false, Some(b'\''))
                            } else if bytes[p] == b'"' {
                                p += 1;
                                (true, Some(b'"'))
                            } else {
                                (true, None)
                            };
                            let id_start = p;
                            while p < bytes.len()
                                && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_')
                            {
                                p += 1;
                            }
                            if p > id_start {
                                let valid_close = match quote {
                                    Some(q) => {
                                        if p < bytes.len() && bytes[p] == q {
                                            p += 1;
                                            true
                                        } else {
                                            false
                                        }
                                    }
                                    None => true,
                                };
                                if valid_close {
                                    let ident =
                                        String::from_utf8_lossy(&bytes[id_start..if quote.is_some() { p - 1 } else { p }])
                                            .into_owned();
                                    parsed_hd = Some((p, ident, strip_indent, allow_indented_end, interpolate));
                                }
                            }
                        }
                    }
                    if let Some((end_p, ident, strip_indent, allow_indented_end, interpolate)) = parsed_hd {
                        let tok_idx = tokens.len();
                        tokens.push(Token {
                            kind: TokenKind::Str(String::new()),
                            line, col: 0, len: 1
                        });
                        pending_heredocs.push(PendingHeredoc {
                            ident,
                            strip_indent,
                            allow_indented_end,
                            interpolate,
                            start_line: line,
                            tok_idx,
                        });
                        i = end_p;
                    } else {
                        tokens.push(Token {
                            kind: TokenKind::Shl,
                            line, col: 0, len: 1
                        });
                        i += 2;
                    }
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Lt,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::Ge,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::Shr,
                        line, col: 0, len: 1
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Gt,
                        line, col: 0, len: 1
                    });
                    i += 1;
                }
            }
            b'^' => {
                tokens.push(Token {
                    kind: TokenKind::Caret,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'~' => {
                tokens.push(Token {
                    kind: TokenKind::Tilde,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'?' => {
                tokens.push(Token {
                    kind: TokenKind::Question,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'&' if i + 2 < bytes.len() && bytes[i + 1] == b'&' && bytes[i + 2] == b'=' => {
                tokens.push(Token {
                    kind: TokenKind::AndAndEq,
                    line, col: 0, len: 1
                });
                i += 3;
            }
            b'&' if i + 1 < bytes.len() && bytes[i + 1] == b'&' => {
                tokens.push(Token {
                    kind: TokenKind::AndAnd,
                    line, col: 0, len: 1
                });
                i += 2;
            }
            b'&' if i + 1 < bytes.len() && bytes[i + 1] == b'.' => {
                tokens.push(Token {
                    kind: TokenKind::AmpDot,
                    line, col: 0, len: 1
                });
                i += 2;
            }
            b'&' => {
                tokens.push(Token {
                    kind: TokenKind::Amp,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            b'|' if i + 2 < bytes.len() && bytes[i + 1] == b'|' && bytes[i + 2] == b'=' => {
                tokens.push(Token {
                    kind: TokenKind::OrOrEq,
                    line, col: 0, len: 1
                });
                i += 3;
            }
            b'|' if i + 1 < bytes.len() && bytes[i + 1] == b'|' => {
                tokens.push(Token {
                    kind: TokenKind::OrOr,
                    line, col: 0, len: 1
                });
                i += 2;
            }
            b'|' => {
                tokens.push(Token {
                    kind: TokenKind::Pipe,
                    line, col: 0, len: 1
                });
                i += 1;
            }
            other => {
                let col = byte_col(bytes, i);
                return Err(RubyFrontendError::new(format!(
                    "line {line}: col {col}: unexpected character '{}'",
                    other as char
                )));
            }
        }
        if tokens.len() > iter_tok_len {
            let iter_col = byte_col(bytes, iter_start);
            let iter_len = i.saturating_sub(iter_start).max(1);
            for tok in &mut tokens[iter_tok_len..] {
                if tok.col == 0 {
                    tok.col = iter_col;
                    tok.len = iter_len;
                }
            }
        }
    }

    if !pending_heredocs.is_empty() {
        return Err(RubyFrontendError::new(format!(
            "line {}: unterminated heredoc '{}'",
            pending_heredocs[0].start_line, pending_heredocs[0].ident
        )));
    }

    Ok(())
}

#[derive(Clone, Debug)]
struct Program {
    modules: Vec<ModuleDef>,
    classes: Vec<ClassDef>,
    functions: Vec<FnDef>,
    constants: Vec<(String, Expr)>,
    top_level: Vec<Stmt>,
}

#[derive(Clone, Debug)]
struct ModuleDef {
    name: String,
    constants: Vec<(String, Expr)>,
    methods: Vec<FnDef>,
}

#[derive(Clone, Debug)]
struct ClassDef {
    name: String,
    parent: Option<String>,
    includes: Vec<String>,
    constants: Vec<(String, Expr)>,
    methods: Vec<FnDef>,
}

#[derive(Clone, Debug)]
struct ParamSpec {
    name: String,
    default: Option<Expr>,
}

#[derive(Clone, Debug)]
struct KwParamSpec {
    name: String,
    default: Option<Expr>,
}

fn is_class_method_name(name: &str) -> bool {
    name.starts_with("self.") || (name.starts_with("__super_") && name.contains("_self."))
}

#[derive(Clone, Debug)]
struct FnDef {
    name: String,
    params: Vec<ParamSpec>,
    rest_param: Option<String>,
    kw_params: Vec<KwParamSpec>,
    kw_rest_param: Option<String>,
    block_param: Option<String>,
    body: Vec<Stmt>,
    super_target: Option<String>,
    def_line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryOp {
    Neg,
    Not,
    BitNot,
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
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Match,
    NotMatch,
}

#[derive(Clone, Debug)]
enum AssignTarget {
    Local(String),
    Ivar(String),
    Discard,
    SplatLocal(String),
    SplatIvar(String),
    SplatDiscard,
}

#[derive(Clone, Debug)]
enum Stmt {
    Assign {
        name: String,
        value: Expr,
    },
    MultiAssign {
        targets: Vec<AssignTarget>,
        values: Vec<Expr>,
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
    OrAssign {
        name: String,
        value: Expr,
    },
    AndAssign {
        name: String,
        value: Expr,
    },
    IvarOrAssign {
        name: String,
        value: Expr,
    },
    IvarAndAssign {
        name: String,
        value: Expr,
    },
    IndexAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    IndexOrAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    IndexAndAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    AttrOrAssign {
        receiver: Expr,
        method: String,
        value: Expr,
    },
    AttrAndAssign {
        receiver: Expr,
        method: String,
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
    Break,
    Next,
    Raise(Expr),
    Return(Option<Expr>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
struct Block {
    params: Vec<ParamSpec>,
    rest_param: Option<String>,
    body: Vec<Stmt>,
    closure_id: Option<usize>,
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64),
    Float(f64),
    Bool(bool),
    Nil,
    Sym(String),
    Const(String),
    Str(String),
    Regex {
        pattern: String,
        flags: String,
    },
    Splat(Box<Expr>),
    DoubleSplat(Box<Expr>),
    Var(String),
    Ivar(String),
    SelfRef,
    Array(Vec<Expr>),
    Hash(Vec<(Expr, Expr)>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        exclusive: bool,
    },
    Index(Box<Expr>, Box<Expr>),
    IndexCompoundAssign {
        target: Box<Expr>,
        key: Box<Expr>,
        op: BinOp,
        value: Box<Expr>,
    },
    Defined(Box<Expr>),
    Call {
        name: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    SafeCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    Super {
        explicit_args: Option<Vec<Expr>>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    Lambda {
        params: Vec<ParamSpec>,
        rest_param: Option<String>,
        kw_rest_param: Option<String>,
        body: Vec<Stmt>,
        closure_id: usize,
    },
    Yield(Vec<Expr>),
    BlockGiven,
    NewObject {
        class_name: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
    },
    If {
        cond: Box<Expr>,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    Case {
        subject: Box<Expr>,
        whens: Vec<(Vec<Expr>, Vec<Stmt>)>,
        else_body: Vec<Stmt>,
    },
    Begin {
        body: Vec<Stmt>,
        rescue_var: Option<String>,
        rescue_body: Vec<Stmt>,
        ensure_body: Vec<Stmt>,
    },
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    in_block_params: bool,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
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

    fn parse_program(&mut self) -> Result<Program, RubyFrontendError> {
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
struct ClassShapeLayout {
    shape_id: u32,
    field_slots: HashMap<String, usize>,
    field_syms: Vec<u32>,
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

fn expr_is_known_int_static(expr: &Expr, known_ints: &HashSet<String>) -> bool {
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

fn compute_known_int_locals(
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

fn resolve_program_classes(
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

fn compute_program_salt(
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
struct FnSig {
    slot: SlotId,
    params: Vec<ParamSpec>,
    has_rest: bool,
    kw_params: Vec<KwParamSpec>,
    has_kw_rest: bool,
    is_coroutine: bool,
}

impl FnSig {
    fn min_args(&self) -> usize {
        self.params
            .iter()
            .take_while(|p| p.default.is_none())
            .count()
    }
    fn max_args(&self) -> usize {
        self.params.len()
    }
    fn accepts_call(&self, pos_count: usize, kw_names: &[&str]) -> bool {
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
struct ClosurePlan {
    id: usize,
    params: Vec<ParamSpec>,
    rest_param: Option<String>,
    kw_rest_param: Option<String>,
    body: Vec<Stmt>,
    current_class: Option<String>,
    in_class_method: bool,
    captures: Vec<String>,
    boxed_vars: HashSet<String>,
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

fn should_inline_iter_block(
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

fn stmts_contain_receive(stmts: &[Stmt]) -> bool {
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

fn collect_all_locals_in_expr(expr: &Expr, out: &mut BTreeSet<String>) {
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

fn collect_all_locals_in_stmts(stmts: &[Stmt], out: &mut BTreeSet<String>) {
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

fn hoist_program_receives(prog: &mut Program) {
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

struct ClosureAnalysis {
    closures: Vec<ClosurePlan>,
    class_boxed: HashMap<(String, String), HashSet<String>>,
    fn_boxed: HashMap<String, HashSet<String>>,
    top_boxed: HashSet<String>,
}

fn assign_and_analyze_closures(prog: &mut Program) -> ClosureAnalysis {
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

struct SlotLayout {
    slot_names: Vec<String>,
    slot_ids: Vec<SlotId>,
    slot_map: BTreeMap<String, SlotId>,
    next_slot_id: SlotId,
    fn_sigs: HashMap<String, FnSig>,
    class_sigs: HashMap<(String, String), FnSig>,
    class_shapes: HashMap<String, ClassShapeLayout>,
    class_fields: BTreeMap<String, Vec<String>>,
    class_ancestors: HashMap<String, Vec<String>>,
    method_dispatch: HashMap<String, Vec<(u32, FnSig)>>,
    entry_slot: SlotId,
    closures: Vec<ClosurePlan>,
    closure_slots: Vec<SlotId>,
    class_boxed: HashMap<(String, String), HashSet<String>>,
    fn_boxed: HashMap<String, HashSet<String>>,
    top_boxed: HashSet<String>,
    constants: BTreeMap<String, Expr>,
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

fn build_slot_layout(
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

#[derive(Clone)]
struct LoopFrame {
    next_label: LabelId,
    break_label: LabelId,
    rescue_depth: usize,
}

struct FnLowerer<'a> {
    layout: &'a SlotLayout,
    b: IrBuilder,
    locals: HashMap<String, VReg>,
    boxed_locals: HashSet<String>,
    known_ints: HashSet<String>,
    var_classes: HashMap<String, String>,
    current_class: Option<String>,
    in_class_method: bool,
    current_fn_params: Vec<ParamSpec>,
    current_fn_kw_params: Vec<KwParamSpec>,
    current_super_target: Option<String>,
    loop_stack: Vec<LoopFrame>,
    rescue_stack: Vec<LabelId>,
    ensure_stack: Vec<Vec<Stmt>>,
    zero: VReg,
    one_raw: VReg,
    two_raw: VReg,
    nil: VReg,
    v_true: VReg,
    v_false: VReg,
    ret_val: VReg,
    ret_label: LabelId,
    coro_enabled: bool,
    coro_locals: Vec<String>,
    coro_frame: Option<VReg>,
    coro_fresh_label: Option<LabelId>,
    coro_dispatch_label: Option<LabelId>,
    coro_resume_points: Vec<(i64, LabelId, usize)>,
    relocs: Vec<IrRelocation>,
    const_eval_depth: usize,
    in_closure: bool,
}

impl<'a> FnLowerer<'a> {
    fn emit_sym_imm(&mut self, name: &str) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self
            .b
            .const_i64(RedValue::from_symbol(intern_symbol(name)).0);
        self.relocs.push(IrRelocation {
            inst_index: idx,
            kind: RelocKind::SymbolImm,
            target: name.to_string(),
        });
        v
    }

    fn emit_sym_id_imm(&mut self, sym_id: u32) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(RedValue::from_symbol(sym_id).0);
        if let Some(name) = symbol_name(sym_id) {
            self.relocs.push(IrRelocation {
                inst_index: idx,
                kind: RelocKind::SymbolImm,
                target: name,
            });
        }
        v
    }

    fn emit_class_shape_imm(&mut self, class_name: &str, shape_id: u32) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(RedValue::from_int(shape_id as i64).0);
        self.relocs.push(IrRelocation {
            inst_index: idx,
            kind: RelocKind::ClassShapeImm,
            target: class_name.to_string(),
        });
        v
    }

    fn slot_name_for_id(&self, slot_id: SlotId) -> Option<String> {
        self.layout
            .slot_names
            .iter()
            .zip(self.layout.slot_ids.iter())
            .find(|(_, &sid)| sid == slot_id)
            .map(|(n, _)| n.clone())
            .or_else(|| {
                self.layout
                    .slot_map
                    .iter()
                    .find(|(_, &sid)| sid == slot_id)
                    .map(|(n, _)| n.clone())
            })
    }

    fn emit_slot_id_raw(&mut self, slot_id: SlotId) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(slot_id as i64);
        if let Some(target) = self.slot_name_for_id(slot_id) {
            self.relocs.push(IrRelocation {
                inst_index: idx,
                kind: RelocKind::SlotImmRaw,
                target,
            });
        }
        v
    }

    fn emit_slot_id_fixnum(&mut self, slot_id: SlotId) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(RedValue::from_int(slot_id as i64).0);
        if let Some(target) = self.slot_name_for_id(slot_id) {
            self.relocs.push(IrRelocation {
                inst_index: idx,
                kind: RelocKind::SlotImmFixnum,
                target,
            });
        }
        v
    }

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
            boxed_locals: HashSet::new(),
            known_ints: HashSet::new(),
            var_classes: HashMap::new(),
            current_class,
            in_class_method: false,
            current_fn_params: Vec::new(),
            current_fn_kw_params: Vec::new(),
            current_super_target: None,
            loop_stack: Vec::new(),
            rescue_stack: Vec::new(),
            ensure_stack: Vec::new(),
            zero,
            one_raw,
            two_raw,
            nil,
            v_true,
            v_false,
            ret_val,
            ret_label,
            coro_enabled: false,
            coro_locals: Vec::new(),
            coro_frame: None,
            coro_fresh_label: None,
            coro_dispatch_label: None,
            coro_resume_points: Vec::new(),
            relocs: Vec::new(),
            const_eval_depth: 0,
            in_closure: false,
        }
    }

    fn resolve_const_expr(&self, name: &str) -> Option<&Expr> {
        if let Some(e) = self.layout.constants.get(name) {
            return Some(e);
        }
        if !name.contains("::") {
            if let Some(scope) = &self.current_class {
                let mut cur = scope.as_str();
                loop {
                    let cand = format!("{cur}::{name}");
                    if let Some(e) = self.layout.constants.get(&cand) {
                        return Some(e);
                    }
                    if let Some(pos) = cur.rfind("::") {
                        cur = &cur[..pos];
                    } else {
                        break;
                    }
                }
            }
        }
        None
    }

    fn is_known_constant(&self, name: &str) -> bool {
        if self.resolve_const_expr(name).is_some()
            || self.layout.class_ancestors.contains_key(name)
        {
            return true;
        }
        matches!(
            name,
            "Object"
                | "Numeric"
                | "Integer"
                | "Float"
                | "String"
                | "Array"
                | "Hash"
                | "Symbol"
                | "NilClass"
                | "TrueClass"
                | "FalseClass"
                | "Proc"
                | "Range"
                | "Regexp"
                | "Actor"
                | "JSON"
                | "File"
                | "Dir"
                | "Time"
                | "NoMethodError"
                | "ArgumentError"
                | "RuntimeError"
                | "StandardError"
                | "TypeError"
        )
    }

    fn begin_coroutine(&mut self, all_locals: Vec<String>) {
        self.coro_enabled = true;
        self.coro_locals = all_locals;
        for name in &self.coro_locals {
            let v = self.b.new_vreg();
            self.b.mov(v, self.nil);
            self.locals.insert(name.clone(), v);
        }
        let frame = self
            .b
            .call_helper(ACTOR_HELPER_CORO_TAKE_FRAME, self.zero, self.zero);
        let l_fresh = self.b.new_label();
        let l_dispatch = self.b.new_label();
        self.b.branch_eq(frame, self.nil, l_fresh, l_dispatch);
        self.b.bind_label(l_fresh);
        self.coro_frame = Some(frame);
        self.coro_fresh_label = Some(l_fresh);
        self.coro_dispatch_label = Some(l_dispatch);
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

    fn read_local_var(&mut self, name: &str) -> Result<VReg, RubyFrontendError> {
        let Some(&v) = self.locals.get(name) else {
            return Err(RubyFrontendError::new(format!(
                "undefined local variable '{name}'"
            )));
        };
        if self.boxed_locals.contains(name) {
            Ok(self.b.call_helper(ACTOR_HELPER_ARR_GET, v, self.one_raw))
        } else {
            Ok(v)
        }
    }

    fn write_local_var(&mut self, name: &str, val: VReg) {
        if self.boxed_locals.contains(name) {
            let cell = self.locals[name];
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, val, self.zero);
            let _ = self.b.call_helper(ACTOR_HELPER_ARR_SET, cell, self.one_raw);
        } else {
            let dst = self.get_or_alloc_local(name);
            self.b.mov(dst, val);
        }
    }

    fn box_param(&mut self, name: &str, init_val: VReg) {
        let cell = self
            .b
            .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
        let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, cell, init_val);
        if self.coro_enabled {
            let dst = self.get_or_alloc_local(name);
            self.b.mov(dst, cell);
        } else {
            self.locals.insert(name.to_string(), cell);
        }
        self.boxed_locals.insert(name.to_string());
    }

    fn prebox_locals(&mut self, vars: &HashSet<String>) {
        let mut sorted: Vec<&String> = vars.iter().collect();
        sorted.sort();
        for name in sorted {
            if name == "self" || self.boxed_locals.contains(name) {
                continue;
            }
            let init_v = self.locals.get(name.as_str()).copied().unwrap_or(self.nil);
            self.box_param(name, init_v);
        }
    }

    fn resolve_slot_target(&self, name: &str) -> Result<SlotId, RubyFrontendError> {
        if let Some(sig) = self.layout.fn_sigs.get(name) {
            return Ok(sig.slot);
        }
        if let Some(sig) = self
            .layout
            .class_sigs
            .get(&(name.to_string(), "on_message".to_string()))
        {
            return Ok(sig.slot);
        }
        Err(RubyFrontendError::new(format!(
            "unknown actor handler/function ':{name}'"
        )))
    }

    fn emit_unwind_check(&mut self) {
        let has_exc = self
            .b
            .call_helper(ACTOR_HELPER_HAS_EXC, self.zero, self.zero);
        let l_unwind = self.b.new_label();
        let l_ok = self.b.new_label();
        self.b.branch_eq(has_exc, self.v_true, l_unwind, l_ok);
        self.b.bind_label(l_unwind);
        if let Some(&l_catch) = self.rescue_stack.last() {
            self.b.jump(l_catch);
        } else {
            self.b.mov(self.ret_val, self.nil);
            self.b.jump(self.ret_label);
        }
        self.b.bind_label(l_ok);
    }

    fn lower_args_with_splats(
        &mut self,
        args: &[Expr],
        kw_args: &[(String, Expr)],
    ) -> Result<(VReg, Option<VReg>), RubyFrontendError> {
        let pos_arr = self
            .b
            .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
        for a in args {
            if let Expr::Splat(inner) = a {
                let sv = self.lower_expr(inner)?;
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_EXTEND, pos_arr, sv);
            } else {
                let av = self.lower_expr(a)?;
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, pos_arr, av);
            }
        }
        let kw_map = if kw_args.is_empty() {
            None
        } else {
            let map = self
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
            for (k, v) in kw_args {
                if k == "**" {
                    let src_expr = match v {
                        Expr::DoubleSplat(inner) => inner.as_ref(),
                        other => other,
                    };
                    let hv = self.lower_expr(src_expr)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, map, hv);
                } else {
                    let ks = self.emit_sym_imm(k);
                    let vv = self.lower_expr(v)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, map, ks);
                }
            }
            Some(map)
        };
        Ok((pos_arr, kw_map))
    }

    fn call_sig_slot_splat(
        &mut self,
        sig: &FnSig,
        fixed_self: Option<VReg>,
        pos_arr: VReg,
        kw_map: Option<VReg>,
        block_v: Option<VReg>,
    ) -> Result<VReg, RubyFrontendError> {
        let arr_len = self.b.call_helper(ACTOR_HELPER_LEN, pos_arr, self.zero);
        let v_undef = self.b.const_i64(RED_UNDEF);
        let mut all_params = Vec::with_capacity(
            sig.params.len()
                + usize::from(sig.has_rest)
                + sig.kw_params.len()
                + usize::from(sig.has_kw_rest),
        );
        for i in 0..sig.params.len() {
            let idx_v = self.b.const_i64(RedValue::from_int(i as i64).0);
            let slot_v = self.b.new_vreg();
            let l_get = self.b.new_label();
            let l_miss = self.b.new_label();
            let l_done = self.b.new_label();
            self.b.branch_lt(idx_v, arr_len, l_get, l_miss);
            self.b.bind_label(l_get);
            let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, pos_arr, idx_v);
            self.b.mov(slot_v, ev);
            self.b.jump(l_done);
            self.b.bind_label(l_miss);
            self.b.mov(slot_v, v_undef);
            self.b.jump(l_done);
            self.b.bind_label(l_done);
            all_params.push(slot_v);
        }
        if sig.has_rest {
            let start_v = self
                .b
                .const_i64(RedValue::from_int(sig.params.len() as i64).0);
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, self.nil, self.zero);
            let rest_v = self
                .b
                .call_helper(ACTOR_HELPER_ARR_SLICE, pos_arr, start_v);
            all_params.push(rest_v);
        }
        if !sig.kw_params.is_empty() || sig.has_kw_rest {
            let km = if let Some(m) = kw_map {
                m
            } else {
                self.b.call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero)
            };
            for kp in &sig.kw_params {
                let ks = self.emit_sym_imm(&kp.name);
                let has = self.b.call_helper(ACTOR_HELPER_HAS_KEY, km, ks);
                let kv = self.b.new_vreg();
                let l_hit = self.b.new_label();
                let l_miss = self.b.new_label();
                let l_done = self.b.new_label();
                self.b.branch_eq(has, self.v_true, l_hit, l_miss);
                self.b.bind_label(l_hit);
                let got = self.b.call_helper(ACTOR_HELPER_MAP_GET, km, ks);
                self.b.mov(kv, got);
                self.b.jump(l_done);
                self.b.bind_label(l_miss);
                self.b.mov(kv, v_undef);
                self.b.jump(l_done);
                self.b.bind_label(l_done);
                all_params.push(kv);
            }
            if sig.has_kw_rest {
                if sig.kw_params.is_empty() {
                    all_params.push(km);
                } else {
                    let rest_m = self
                        .b
                        .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, rest_m, km);
                    for kp in &sig.kw_params {
                        let ks = self.emit_sym_imm(&kp.name);
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_DELETE, rest_m, ks);
                    }
                    all_params.push(rest_m);
                }
            }
        }
        let (a0, a1, extra_start) = if let Some(sv) = fixed_self {
            let arg1 = all_params.first().copied().unwrap_or(self.nil);
            (sv, arg1, 1usize)
        } else {
            let arg0 = all_params.first().copied().unwrap_or(self.nil);
            let arg1 = all_params.get(1).copied().unwrap_or(self.nil);
            (arg0, arg1, 2usize)
        };
        if all_params.len() > extra_start {
            for &extra in all_params[extra_start..].iter().rev() {
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, extra, self.zero);
            }
        }
        let blk_arg = block_v.unwrap_or(self.nil);
        let slot_v = self.emit_slot_id_raw(sig.slot);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_PUSH, slot_v, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_PUSH, blk_arg, self.zero);
        let res = self.b.call_slot(sig.slot, a0, a1);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_POP, self.zero, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_POP, self.zero, self.zero);
        self.emit_unwind_check();
        Ok(res)
    }

    fn call_sig_slot(
        &mut self,
        label: &str,
        sig: &FnSig,
        fixed_self: Option<VReg>,
        user_args: &[VReg],
        kw_args: &[(String, VReg)],
        block_v: Option<VReg>,
    ) -> Result<VReg, RubyFrontendError> {
        if sig.is_coroutine {
            return Err(RubyFrontendError::new(format!(
                "cannot call coroutine function '{label}' synchronously; spawn it as an actor instead"
            )));
        }
        let min_a = sig.min_args();
        let max_a = sig.max_args();
        let mut all_params = Vec::with_capacity(
            max_a + usize::from(sig.has_rest) + sig.kw_params.len() + usize::from(sig.has_kw_rest),
        );

        if sig.has_rest || sig.has_kw_rest {
            if user_args.len() < min_a || (!sig.has_rest && user_args.len() > max_a) {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {}, expected {}..={})",
                    user_args.len(),
                    min_a,
                    if sig.has_rest { "inf".to_string() } else { max_a.to_string() }
                )));
            }
            let fixed_take = user_args.len().min(max_a);
            all_params.extend_from_slice(&user_args[..fixed_take]);
            if all_params.len() < max_a {
                let v_undef = self.b.const_i64(RED_UNDEF);
                all_params.resize(max_a, v_undef);
            }
            if sig.has_rest {
                let rest_arr = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                for &extra in &user_args[fixed_take..] {
                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, rest_arr, extra);
                }
                all_params.push(rest_arr);
            }
            let mut kw_map_reg: Option<VReg> = None;
            let mut named_kw: HashMap<&str, VReg> = HashMap::new();
            for (k, v) in kw_args {
                if k == "**" {
                    let m = *kw_map_reg.get_or_insert_with(|| {
                        self.b
                            .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero)
                    });
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, m, *v);
                } else if sig.kw_params.iter().any(|kp| kp.name == *k) {
                    named_kw.insert(k.as_str(), *v);
                } else if !sig.has_kw_rest {
                    return Err(RubyFrontendError::new(format!(
                        "unknown keyword argument ':{k}' for '{label}'"
                    )));
                }
            }
            if !sig.kw_params.is_empty() {
                let v_undef = self.b.const_i64(RED_UNDEF);
                for kp in &sig.kw_params {
                    if let Some(&kv) = named_kw.get(kp.name.as_str()) {
                        all_params.push(kv);
                    } else if let Some(m) = kw_map_reg {
                        let ks = self.emit_sym_imm(&kp.name);
                        let has = self.b.call_helper(ACTOR_HELPER_HAS_KEY, m, ks);
                        let kv = self.b.new_vreg();
                        let l_hit = self.b.new_label();
                        let l_miss = self.b.new_label();
                        let l_done = self.b.new_label();
                        self.b.branch_eq(has, self.v_true, l_hit, l_miss);
                        self.b.bind_label(l_hit);
                        let got = self.b.call_helper(ACTOR_HELPER_MAP_GET, m, ks);
                        self.b.mov(kv, got);
                        self.b.jump(l_done);
                        self.b.bind_label(l_miss);
                        self.b.mov(kv, v_undef);
                        self.b.jump(l_done);
                        self.b.bind_label(l_done);
                        all_params.push(kv);
                    } else if kp.default.is_some() {
                        all_params.push(v_undef);
                    } else {
                        return Err(RubyFrontendError::new(format!(
                            "missing required keyword ':{}' for '{label}'",
                            kp.name
                        )));
                    }
                }
            }
            if sig.has_kw_rest {
                let out_m = self
                    .b
                    .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
                for (k, v) in kw_args {
                    if k == "**" {
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, out_m, *v);
                    } else if !sig.kw_params.iter().any(|kp| kp.name == *k) {
                        let ks = self.emit_sym_imm(k);
                        let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, *v, self.zero);
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, out_m, ks);
                    }
                }
                for kp in &sig.kw_params {
                    let ks = self.emit_sym_imm(&kp.name);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_DELETE, out_m, ks);
                }
                all_params.push(out_m);
            }
        } else if !sig.kw_params.is_empty() {
            if user_args.len() < min_a || user_args.len() > max_a {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {}, expected {}..={})",
                    user_args.len(),
                    min_a,
                    max_a
                )));
            }
            let mut kw_map: HashMap<&str, VReg> = HashMap::with_capacity(kw_args.len());
            for (k, v) in kw_args {
                if !sig.kw_params.iter().any(|kp| kp.name == *k) {
                    return Err(RubyFrontendError::new(format!(
                        "unknown keyword argument ':{k}' for '{label}'"
                    )));
                }
                if kw_map.insert(k.as_str(), *v).is_some() {
                    return Err(RubyFrontendError::new(format!(
                        "duplicate keyword argument ':{k}' for '{label}'"
                    )));
                }
            }
            all_params.extend_from_slice(user_args);
            let mut undef_reg: Option<VReg> = None;
            let mut get_undef = |b: &mut IrBuilder| -> VReg {
                *undef_reg.get_or_insert_with(|| b.const_i64(RED_UNDEF))
            };
            if all_params.len() < max_a {
                let u = get_undef(&mut self.b);
                all_params.resize(max_a, u);
            }
            for kp in &sig.kw_params {
                if let Some(&kv) = kw_map.get(kp.name.as_str()) {
                    all_params.push(kv);
                } else if kp.default.is_some() {
                    let u = get_undef(&mut self.b);
                    all_params.push(u);
                } else {
                    return Err(RubyFrontendError::new(format!(
                        "missing required keyword ':{}' for '{label}'",
                        kp.name
                    )));
                }
            }
        } else if !kw_args.is_empty() {
            if user_args.len() + 1 < min_a || user_args.len() + 1 > max_a {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {} positional + options hash, expected {}..={})",
                    user_args.len(),
                    min_a,
                    max_a
                )));
            }
            all_params.extend_from_slice(user_args);
            let opt_map = self
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
            for (k, v) in kw_args {
                let ks = self.emit_sym_imm(k);
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, *v, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, opt_map, ks);
            }
            all_params.push(opt_map);
            if all_params.len() < max_a {
                let v_undef = self.b.const_i64(RED_UNDEF);
                all_params.resize(max_a, v_undef);
            }
        } else {
            if user_args.len() < min_a || user_args.len() > max_a {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {}, expected {}..={})",
                    user_args.len(),
                    min_a,
                    max_a
                )));
            }
            all_params.extend_from_slice(user_args);
            if all_params.len() < max_a {
                let v_undef = self.b.const_i64(RED_UNDEF);
                all_params.resize(max_a, v_undef);
            }
        }

        let (a0, a1, extra_start) = if let Some(sv) = fixed_self {
            let arg1 = all_params.first().copied().unwrap_or(self.nil);
            (sv, arg1, 1usize)
        } else {
            let arg0 = all_params.first().copied().unwrap_or(self.nil);
            let arg1 = all_params.get(1).copied().unwrap_or(self.nil);
            (arg0, arg1, 2usize)
        };

        if all_params.len() > extra_start {
            for &extra in all_params[extra_start..].iter().rev() {
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, extra, self.zero);
            }
        }

        let blk_arg = block_v.unwrap_or(self.nil);
        let slot_v = self.emit_slot_id_raw(sig.slot);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_PUSH, slot_v, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_PUSH, blk_arg, self.zero);
        let res = self.b.call_slot(sig.slot, a0, a1);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_POP, self.zero, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_POP, self.zero, self.zero);
        self.emit_unwind_check();
        Ok(res)
    }

    fn lower_closure_alloc(&mut self, closure_id: usize) -> Result<VReg, RubyFrontendError> {
        let plan = &self.layout.closures[closure_id];
        let slot_id = self.layout.closure_slots[closure_id];
        let slot_v = self.emit_slot_id_fixnum(slot_id);
        let env_v = if plan.captures.is_empty() {
            self.nil
        } else {
            let arr = self
                .b
                .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
            for cap in &plan.captures {
                let cap_v = *self.locals.get(cap).ok_or_else(|| {
                    RubyFrontendError::new(format!("missing captured variable '{cap}'"))
                })?;
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, cap_v);
            }
            arr
        };
        Ok(self.b.call_helper(ACTOR_HELPER_CLOSURE_NEW, slot_v, env_v))
    }

    fn eval_block_opt(
        &mut self,
        block: Option<&Block>,
        block_arg: Option<&Expr>,
    ) -> Result<Option<VReg>, RubyFrontendError> {
        if let Some(blk) = block {
            let cid = blk.closure_id.ok_or_else(|| {
                RubyFrontendError::new("internal error: missing closure_id on block")
            })?;
            Ok(Some(self.lower_closure_alloc(cid)?))
        } else if let Some(ba) = block_arg {
            Ok(Some(self.lower_expr(ba)?))
        } else {
            Ok(None)
        }
    }

    fn call_closure_vreg(&mut self, closure_v: VReg, arg_regs: &[VReg]) -> VReg {
        for &a in arg_regs.iter().rev() {
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, a, self.zero);
        }
        let argc_v = self
            .b
            .const_i64(RedValue::from_int(arg_regs.len() as i64).0);
        let res = self
            .b
            .call_helper(ACTOR_HELPER_CLOSURE_CALL, closure_v, argc_v);
        self.emit_unwind_check();
        res
    }

    fn intersect_var_classes(
        left: &HashMap<String, String>,
        right: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for (k, v) in left {
            if right.get(k) == Some(v) {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    fn branch_on_ruby_truthy(&mut self, val: VReg, if_true: LabelId, if_false: LabelId) {
        let not_nil_mask = self.b.const_i64(!0x04i64);
        let masked = self.b.bit_and(val, not_nil_mask);
        self.b.branch_eq(masked, self.zero, if_false, if_true);
    }

    fn emit_sym_str(&mut self, text: &str) -> VReg {
        let sym_v = self.emit_sym_imm(text);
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
            Expr::SelfRef => {
                if self.in_class_method {
                    None
                } else {
                    self.current_class.clone()
                }
            }
            Expr::Var(name) => self.var_classes.get(name).cloned(),
            Expr::NewObject { class_name, .. } => Some(class_name.clone()),
            Expr::Regex { .. } => Some("Regexp".to_string()),
            Expr::Lambda { .. } => Some("Proc".to_string()),
            _ => None,
        }
    }

    fn lower_if(
        &mut self,
        cond: &Expr,
        then_body: &[Stmt],
        else_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let l_then = self.b.new_label();
        let l_else = self.b.new_label();
        let l_end = self.b.new_label();
        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);

        self.lower_cond_branch(cond, l_then, l_else)?;

        let before_vc = self.var_classes.clone();

        self.b.bind_label(l_then);
        let tv = self.lower_stmts(then_body)?;
        self.b.mov(res, tv);
        self.b.jump(l_end);
        let then_vc = std::mem::replace(&mut self.var_classes, before_vc);

        self.b.bind_label(l_else);
        if !else_body.is_empty() {
            let ev = self.lower_stmts(else_body)?;
            self.b.mov(res, ev);
        }
        self.b.jump(l_end);
        self.var_classes = Self::intersect_var_classes(&then_vc, &self.var_classes);

        self.b.bind_label(l_end);
        Ok(res)
    }

    fn lower_case(
        &mut self,
        subject: &Expr,
        whens: &[(Vec<Expr>, Vec<Stmt>)],
        else_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let subj_v = self.lower_expr(subject)?;
        let l_end = self.b.new_label();
        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);

        let before_vc = self.var_classes.clone();
        let mut branch_vcs = Vec::with_capacity(whens.len() + 1);
        let range_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_RANGE).0);
        let regex_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_REGEX).0);

        for (patterns, body) in whens {
            let l_match = self.b.new_label();
            let l_next_when = self.b.new_label();
            for pat in patterns {
                let pv = self.lower_expr(pat)?;
                let matched = if matches!(pat, Expr::Range { .. }) {
                    self.b.call_helper(ACTOR_HELPER_INCLUDE, pv, subj_v)
                } else if matches!(pat, Expr::Regex { .. }) {
                    self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_BOOL, subj_v, pv)
                } else if matches!(
                    pat,
                    Expr::Int(_)
                        | Expr::Float(_)
                        | Expr::Bool(_)
                        | Expr::Nil
                        | Expr::Sym(_)
                        | Expr::Const(_)
                        | Expr::Str(_)
                ) {
                    self.b.call_helper(ACTOR_HELPER_VAL_EQ, subj_v, pv)
                } else {
                    let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, pv, self.zero);
                    let cmp = self.b.new_vreg();
                    let l_rng = self.b.new_label();
                    let l_not_rng = self.b.new_label();
                    let l_re = self.b.new_label();
                    let l_eq = self.b.new_label();
                    let l_chk = self.b.new_label();
                    self.b.branch_eq(tv, range_tag, l_rng, l_not_rng);
                    self.b.bind_label(l_rng);
                    let r_inc = self.b.call_helper(ACTOR_HELPER_INCLUDE, pv, subj_v);
                    self.b.mov(cmp, r_inc);
                    self.b.jump(l_chk);
                    self.b.bind_label(l_not_rng);
                    self.b.branch_eq(tv, regex_tag, l_re, l_eq);
                    self.b.bind_label(l_re);
                    let r_m = self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_BOOL, subj_v, pv);
                    self.b.mov(cmp, r_m);
                    self.b.jump(l_chk);
                    self.b.bind_label(l_eq);
                    let e_eq = self.b.call_helper(ACTOR_HELPER_VAL_EQ, subj_v, pv);
                    self.b.mov(cmp, e_eq);
                    self.b.jump(l_chk);
                    self.b.bind_label(l_chk);
                    cmp
                };
                let l_miss = self.b.new_label();
                self.b.branch_eq(matched, self.v_true, l_match, l_miss);
                self.b.bind_label(l_miss);
            }
            self.b.jump(l_next_when);

            self.b.bind_label(l_match);
            self.var_classes = before_vc.clone();
            let bv = self.lower_stmts(body)?;
            self.b.mov(res, bv);
            self.b.jump(l_end);
            branch_vcs.push(self.var_classes.clone());

            self.b.bind_label(l_next_when);
        }

        self.var_classes = before_vc;
        if !else_body.is_empty() {
            let ev = self.lower_stmts(else_body)?;
            self.b.mov(res, ev);
        }
        self.b.jump(l_end);
        branch_vcs.push(self.var_classes.clone());

        let mut merged = branch_vcs.remove(0);
        for bvc in branch_vcs {
            merged = Self::intersect_var_classes(&merged, &bvc);
        }
        self.var_classes = merged;

        self.b.bind_label(l_end);
        Ok(res)
    }

    fn lower_begin(
        &mut self,
        body: &[Stmt],
        rescue_var: Option<&str>,
        rescue_body: &[Stmt],
        ensure_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let has_rescue = rescue_var.is_some() || !rescue_body.is_empty();
        if !has_rescue && ensure_body.is_empty() {
            return self.lower_stmts(body);
        }

        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);
        let l_catch = self.b.new_label();
        let l_after_rescue = self.b.new_label();
        let l_done = self.b.new_label();

        let _ = self
            .b
            .call_helper(ACTOR_HELPER_RESCUE_ENTER, self.zero, self.zero);
        self.rescue_stack.push(l_catch);
        self.ensure_stack.push(ensure_body.to_vec());

        let before_vc = self.var_classes.clone();
        let bv = self.lower_stmts(body)?;
        self.b.mov(res, bv);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
        self.b.jump(l_after_rescue);

        self.rescue_stack.pop();
        let body_vc = std::mem::replace(&mut self.var_classes, before_vc.clone());

        self.b.bind_label(l_catch);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
        if has_rescue {
            let exc_v = self
                .b
                .call_helper(ACTOR_HELPER_TAKE_EXC, self.zero, self.zero);
            if let Some(vname) = rescue_var {
                self.write_local_var(vname, exc_v);
                self.var_classes.remove(vname);
            }
            let rv = self.lower_stmts(rescue_body)?;
            self.b.mov(res, rv);
            self.b.jump(l_after_rescue);
            self.var_classes = Self::intersect_var_classes(&body_vc, &self.var_classes);
        } else {
            // Ensure-only exception path: run ensure_body then propagate exception outward
            self.ensure_stack.pop();
            if !ensure_body.is_empty() {
                let _ = self.lower_stmts(ensure_body)?;
            }
            if let Some(&outer_catch) = self.rescue_stack.last() {
                self.b.jump(outer_catch);
            } else {
                let exc_v = self
                    .b
                    .call_helper(ACTOR_HELPER_TAKE_EXC, self.zero, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_RAISE, exc_v, self.zero);
                self.b.mov(self.ret_val, self.nil);
                self.b.jump(self.ret_label);
            }
            // Re-push for normal pop below
            self.ensure_stack.push(ensure_body.to_vec());
            self.var_classes = Self::intersect_var_classes(&body_vc, &before_vc);
        }

        self.b.bind_label(l_after_rescue);
        self.ensure_stack.pop();
        if !ensure_body.is_empty() {
            let _ = self.lower_stmts(ensure_body)?;
        }
        self.b.jump(l_done);
        self.b.bind_label(l_done);
        Ok(res)
    }

    fn read_ivar_on(&mut self, self_v: VReg, name: &str) -> VReg {
        if let Some(slot_idx) = self.current_ivar_slot(name) {
            let slot_v = self.b.const_i64(RedValue::from_int(slot_idx as i64).0);
            self.b
                .call_helper(ACTOR_HELPER_OBJ_GET_SLOT, self_v, slot_v)
        } else {
            let fld = self.emit_sym_imm(name);
            self.b.call_helper(ACTOR_HELPER_OBJ_GET_FIELD, self_v, fld)
        }
    }

    fn write_ivar_on(&mut self, self_v: VReg, name: &str, rv: VReg) {
        if let Some(slot_idx) = self.current_ivar_slot(name) {
            let slot_v = self.b.const_i64(RedValue::from_int(slot_idx as i64).0);
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, self.zero);
            let _ = self
                .b
                .call_helper(ACTOR_HELPER_OBJ_SET_SLOT, self_v, slot_v);
        } else {
            let fld = self.emit_sym_imm(name);
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, self.zero);
            let _ = self.b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, self_v, fld);
        }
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
                self.write_local_var(name, rv);
                Ok(rv)
            }
            Stmt::MultiAssign { targets, values } => {
                // Evaluate ALL RHS expressions into fresh temps first so swaps like `a, b = b, a` are atomic.
                let mut rhs_regs = Vec::with_capacity(values.len());
                for v in values {
                    let raw = self.lower_expr(v)?;
                    let tmp = self.b.new_vreg();
                    self.b.mov(tmp, raw);
                    rhs_regs.push(tmp);
                }
                let write_target = |this: &mut Self, t: &AssignTarget, rv: VReg| -> Result<(), RubyFrontendError> {
                    match t {
                        AssignTarget::Local(n) | AssignTarget::SplatLocal(n) => {
                            this.var_classes.remove(n);
                            this.write_local_var(n, rv);
                        }
                        AssignTarget::Ivar(n) | AssignTarget::SplatIvar(n) => {
                            let self_v = *this
                                .locals
                                .get("self")
                                .ok_or_else(|| RubyFrontendError::new("ivar assignment outside instance method"))?;
                            if let Some(slot_idx) = this.current_ivar_slot(n) {
                                let slot_v = this.b.const_i64(RedValue::from_int(slot_idx as i64).0);
                                let _ = this.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, this.zero);
                                let _ = this.b.call_helper(ACTOR_HELPER_OBJ_SET_SLOT, self_v, slot_v);
                            } else {
                                let fld = this.emit_sym_imm(n);
                                let _ = this.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, this.zero);
                                let _ = this.b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, self_v, fld);
                            }
                        }
                        AssignTarget::Discard | AssignTarget::SplatDiscard => {}
                    }
                    Ok(())
                };
                let splat_pos = targets.iter().position(|t| {
                    matches!(
                        t,
                        AssignTarget::SplatLocal(_)
                            | AssignTarget::SplatIvar(_)
                            | AssignTarget::SplatDiscard
                    )
                });
                if rhs_regs.len() == 1 {
                    let rhs = rhs_regs[0];
                    let arr_tag = self
                        .b
                        .const_i64(RedValue::from_int(crate::value::RED_TYPE_ARRAY).0);
                    let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, rhs, self.zero);
                    let l_arr = self.b.new_label();
                    let l_scalar = self.b.new_label();
                    let l_done = self.b.new_label();
                    self.b.branch_eq(tv, arr_tag, l_arr, l_scalar);

                    self.b.bind_label(l_arr);
                    let len_v = self.b.call_helper(ACTOR_HELPER_LEN, rhs, self.zero);
                    match splat_pos {
                        None => {
                            for (i, t) in targets.iter().enumerate() {
                                let idx_v = self.b.const_i64(RedValue::from_int(i as i64).0);
                                let val_v = self.b.new_vreg();
                                let l_ok = self.b.new_label();
                                let l_nil = self.b.new_label();
                                let l_next = self.b.new_label();
                                self.b.branch_lt(idx_v, len_v, l_ok, l_nil);
                                self.b.bind_label(l_ok);
                                let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, rhs, idx_v);
                                self.b.mov(val_v, ev);
                                self.b.jump(l_next);
                                self.b.bind_label(l_nil);
                                self.b.mov(val_v, self.nil);
                                self.b.jump(l_next);
                                self.b.bind_label(l_next);
                                write_target(self, t, val_v)?;
                            }
                        }
                        Some(s) => {
                            let after = targets.len() - s - 1;
                            for (i, t) in targets[..s].iter().enumerate() {
                                let idx_v = self.b.const_i64(RedValue::from_int(i as i64).0);
                                let val_v = self.b.new_vreg();
                                let l_ok = self.b.new_label();
                                let l_nil = self.b.new_label();
                                let l_next = self.b.new_label();
                                self.b.branch_lt(idx_v, len_v, l_ok, l_nil);
                                self.b.bind_label(l_ok);
                                let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, rhs, idx_v);
                                self.b.mov(val_v, ev);
                                self.b.jump(l_next);
                                self.b.bind_label(l_nil);
                                self.b.mov(val_v, self.nil);
                                self.b.jump(l_next);
                                self.b.bind_label(l_next);
                                write_target(self, t, val_v)?;
                            }
                            let s_v = self.b.const_i64(RedValue::from_int(s as i64).0);
                            let end_v = if after == 0 {
                                self.nil
                            } else {
                                let after_raw = self.b.const_i64(RedValue::from_int(after as i64).0);
                                let diff = self.b.sub(len_v, after_raw);
                                let raw_end = self.b.add(diff, self.one_raw);
                                let clamped = self.b.new_vreg();
                                let l_keep = self.b.new_label();
                                let l_clamp = self.b.new_label();
                                let l_cdone = self.b.new_label();
                                self.b.branch_lt(raw_end, s_v, l_clamp, l_keep);
                                self.b.bind_label(l_clamp);
                                self.b.mov(clamped, s_v);
                                self.b.jump(l_cdone);
                                self.b.bind_label(l_keep);
                                self.b.mov(clamped, raw_end);
                                self.b.jump(l_cdone);
                                self.b.bind_label(l_cdone);
                                clamped
                            };
                            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, end_v, self.zero);
                            let slice_v = self.b.call_helper(ACTOR_HELPER_ARR_SLICE, rhs, s_v);
                            write_target(self, &targets[s], slice_v)?;
                            for (j, t) in targets[s + 1..].iter().enumerate() {
                                let off = (after - j) as i64;
                                let off_raw = self.b.const_i64(RedValue::from_int(off).0);
                                let diff = self.b.sub(len_v, off_raw);
                                let idx_v = self.b.add(diff, self.one_raw);
                                let val_v = self.b.new_vreg();
                                let l_ok = self.b.new_label();
                                let l_nil = self.b.new_label();
                                let l_next = self.b.new_label();
                                self.b.branch_lt(idx_v, s_v, l_nil, l_ok);
                                self.b.bind_label(l_ok);
                                let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, rhs, idx_v);
                                self.b.mov(val_v, ev);
                                self.b.jump(l_next);
                                self.b.bind_label(l_nil);
                                self.b.mov(val_v, self.nil);
                                self.b.jump(l_next);
                                self.b.bind_label(l_next);
                                write_target(self, t, val_v)?;
                            }
                        }
                    }
                    self.b.jump(l_done);

                    self.b.bind_label(l_scalar);
                    for (i, t) in targets.iter().enumerate() {
                        let is_sp = matches!(
                            t,
                            AssignTarget::SplatLocal(_)
                                | AssignTarget::SplatIvar(_)
                                | AssignTarget::SplatDiscard
                        );
                        let val_v = if is_sp {
                            let arr = self.b.call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                            if i == 0 {
                                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, rhs);
                            }
                            arr
                        } else if i == 0 {
                            rhs
                        } else {
                            self.nil
                        };
                        write_target(self, t, val_v)?;
                    }
                    self.b.jump(l_done);
                    self.b.bind_label(l_done);
                    Ok(rhs)
                } else {
                    match splat_pos {
                        None => {
                            for (i, t) in targets.iter().enumerate() {
                                let rv = rhs_regs.get(i).copied().unwrap_or(self.nil);
                                write_target(self, t, rv)?;
                            }
                        }
                        Some(s) => {
                            let after = targets.len() - s - 1;
                            for (i, t) in targets[..s].iter().enumerate() {
                                let rv = rhs_regs.get(i).copied().unwrap_or(self.nil);
                                write_target(self, t, rv)?;
                            }
                            let splat_end = rhs_regs.len().saturating_sub(after).max(s);
                            let arr = self.b.call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                            if s < rhs_regs.len() {
                                for &ev in &rhs_regs[s..splat_end.min(rhs_regs.len())] {
                                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, ev);
                                }
                            }
                            write_target(self, &targets[s], arr)?;
                            for (j, t) in targets[s + 1..].iter().enumerate() {
                                let r_idx = splat_end + j;
                                let rv = rhs_regs.get(r_idx).copied().unwrap_or(self.nil);
                                write_target(self, t, rv)?;
                            }
                        }
                    }
                    Ok(rhs_regs.first().copied().unwrap_or(self.nil))
                }
            }
            Stmt::CompoundAssign { name, op, value } => {
                let lhs_v = self.read_local_var(name)?;
                let rhs_v = self.lower_expr(value)?;
                let lhs_hint = Expr::Var(name.clone());
                let res = self.lower_binop(*op, lhs_v, rhs_v, Some((&lhs_hint, value)))?;
                self.var_classes.remove(name);
                self.write_local_var(name, res);
                Ok(res)
            }
            Stmt::OrAssign { name, value } | Stmt::AndAssign { name, value } => {
                let is_or = matches!(stmt, Stmt::OrAssign { .. });
                if !self.locals.contains_key(name) {
                    if is_or {
                        if let Some(cls) = self.infer_expr_class(value) {
                            self.var_classes.insert(name.clone(), cls);
                        } else {
                            self.var_classes.remove(name);
                        }
                        let rv = self.lower_expr(value)?;
                        self.write_local_var(name, rv);
                        Ok(rv)
                    } else {
                        self.var_classes.remove(name);
                        self.write_local_var(name, self.nil);
                        Ok(self.nil)
                    }
                } else {
                    let cur = self.read_local_var(name)?;
                    let out = self.b.new_vreg();
                    self.b.mov(out, cur);
                    let l_keep = self.b.new_label();
                    let l_assign = self.b.new_label();
                    let l_done = self.b.new_label();
                    if is_or {
                        self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                    } else {
                        self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                    }
                    self.b.bind_label(l_keep);
                    self.b.jump(l_done);

                    let before_vc = self.var_classes.clone();
                    self.b.bind_label(l_assign);
                    if let Some(cls) = self.infer_expr_class(value) {
                        self.var_classes.insert(name.clone(), cls);
                    } else {
                        self.var_classes.remove(name);
                    }
                    let rv = self.lower_expr(value)?;
                    self.write_local_var(name, rv);
                    self.b.mov(out, rv);
                    self.b.jump(l_done);

                    self.var_classes = Self::intersect_var_classes(&before_vc, &self.var_classes);
                    self.b.bind_label(l_done);
                    Ok(out)
                }
            }
            Stmt::IvarAssign { name, value } => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let rv = self.lower_expr(value)?;
                self.write_ivar_on(self_v, name, rv);
                Ok(rv)
            }
            Stmt::IvarCompoundAssign { name, op, value } => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let cur = self.read_ivar_on(self_v, name);
                let rhs = self.lower_expr(value)?;
                let res = self.lower_binop(*op, cur, rhs, None)?;
                self.write_ivar_on(self_v, name, res);
                Ok(res)
            }
            Stmt::IvarOrAssign { name, value } | Stmt::IvarAndAssign { name, value } => {
                let is_or = matches!(stmt, Stmt::IvarOrAssign { .. });
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let cur = self.read_ivar_on(self_v, name);
                let out = self.b.new_vreg();
                self.b.mov(out, cur);
                let l_keep = self.b.new_label();
                let l_assign = self.b.new_label();
                let l_done = self.b.new_label();
                if is_or {
                    self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                } else {
                    self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                }
                self.b.bind_label(l_keep);
                self.b.jump(l_done);

                self.b.bind_label(l_assign);
                let rv = self.lower_expr(value)?;
                self.write_ivar_on(self_v, name, rv);
                self.b.mov(out, rv);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
            }
            Stmt::IndexAssign { target, key, value } => {
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                let vv = self.lower_expr(value)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_INDEX_SET, tv, kv))
            }
            Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                let is_or = matches!(stmt, Stmt::IndexOrAssign { .. });
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                let cur = self.b.call_helper(ACTOR_HELPER_INDEX_GET, tv, kv);
                let out = self.b.new_vreg();
                self.b.mov(out, cur);
                let l_keep = self.b.new_label();
                let l_assign = self.b.new_label();
                let l_done = self.b.new_label();
                if is_or {
                    self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                } else {
                    self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                }
                self.b.bind_label(l_keep);
                self.b.jump(l_done);

                self.b.bind_label(l_assign);
                let vv = self.lower_expr(value)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_INDEX_SET, tv, kv);
                self.b.mov(out, vv);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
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
                let recv_class = self.infer_expr_class(receiver);
                let rv = self.lower_expr(receiver)?;
                let cur = self.lower_method_call_on_vreg(
                    recv_class.clone(),
                    rv,
                    method,
                    &[],
                    &[],
                    None,
                    None,
                )?;
                let out = self.b.new_vreg();
                self.b.mov(out, cur);
                let l_keep = self.b.new_label();
                let l_assign = self.b.new_label();
                let l_done = self.b.new_label();
                if is_or {
                    self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                } else {
                    self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                }
                self.b.bind_label(l_keep);
                self.b.jump(l_done);

                self.b.bind_label(l_assign);
                let vv = self.lower_expr(value)?;
                let set_name = format!("{method}=");
                let _ = self.dispatch_user_method(recv_class, rv, &set_name, &[vv], &[], None)?;
                self.b.mov(out, vv);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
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
                let before_vc = self.var_classes.clone();

                self.b.bind_label(l_head);
                self.lower_cond_branch(cond, l_body, l_exit)?;

                self.b.bind_label(l_body);
                self.loop_stack.push(LoopFrame {
                    next_label: l_head,
                    break_label: l_exit,
                    rescue_depth: self.rescue_stack.len(),
                });
                let _ = self.lower_stmts(body)?;
                self.loop_stack.pop();
                self.b.jump(l_head);

                self.var_classes = Self::intersect_var_classes(&before_vc, &self.var_classes);
                self.b.bind_label(l_exit);
                Ok(self.nil)
            }
            Stmt::Break => {
                let frame = self
                    .loop_stack
                    .last()
                    .cloned()
                    .ok_or_else(|| RubyFrontendError::new("'break' used outside loop"))?;
                for _ in frame.rescue_depth..self.rescue_stack.len() {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
                }
                self.b.jump(frame.break_label);
                Ok(self.nil)
            }
            Stmt::Next => {
                let Some(frame) = self.loop_stack.last().cloned() else {
                    if self.in_closure {
                        self.b.mov(self.ret_val, self.nil);
                        self.b.jump(self.ret_label);
                        return Ok(self.nil);
                    }
                    return Err(RubyFrontendError::new("'next' used outside loop"));
                };
                for _ in frame.rescue_depth..self.rescue_stack.len() {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
                }
                self.b.jump(frame.next_label);
                Ok(self.nil)
            }
            Stmt::Raise(expr) => {
                let msg = self.lower_expr(expr)?;
                let _ = self.b.call_helper(ACTOR_HELPER_RAISE, msg, self.zero);
                self.emit_unwind_check();
                Ok(self.nil)
            }
            Stmt::Return(expr) => {
                let rv = match expr {
                    Some(e) => self.lower_expr(e)?,
                    None => self.nil,
                };
                self.b.mov(self.ret_val, rv);
                let rescue_depth = self.rescue_stack.len();
                for _ in 0..rescue_depth {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
                }
                let saved_ensures: Vec<Vec<Stmt>> = self.ensure_stack.drain(..).collect();
                let saved_rescues: Vec<LabelId> = self.rescue_stack.drain(..).collect();
                for ens in saved_ensures.iter().rev() {
                    if !ens.is_empty() {
                        let _ = self.lower_stmts(ens)?;
                    }
                }
                self.ensure_stack = saved_ensures;
                self.rescue_stack = saved_rescues;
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

    fn current_ivar_slot(&self, name: &str) -> Option<usize> {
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

    fn lower_cond_branch(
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

    fn lower_binop(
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

    fn lower_expr(&mut self, expr: &Expr) -> Result<VReg, RubyFrontendError> {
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

    fn lower_method_call_on_vreg(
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

    fn dispatch_user_method(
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

    fn finish(self, body: &[Stmt]) -> Result<IrFunction, RubyFrontendError> {
        self.finish_with_relocs(body).map(|(ir, _)| ir)
    }

    fn finish_with_relocs(
        mut self,
        body: &[Stmt],
    ) -> Result<(IrFunction, Vec<IrRelocation>), RubyFrontendError> {
        let last = self.lower_stmts(body)?;
        self.b.mov(self.ret_val, last);
        self.b.jump(self.ret_label);

        if self.coro_enabled {
            let l_dispatch = self.coro_dispatch_label.expect("dispatch label missing");
            let frame = self.coro_frame.expect("coro frame vreg missing");
            self.b.bind_label(l_dispatch);

            for (slot_idx, lname) in self.coro_locals.iter().enumerate() {
                let idx_v = self
                    .b
                    .const_i64(RedValue::from_int((slot_idx + 1) as i64).0);
                let loaded = self.b.call_helper(ACTOR_HELPER_ARR_GET, frame, idx_v);
                let dst = self.locals[lname];
                self.b.mov(dst, loaded);
            }

            let rid_idx = self.b.const_i64(RedValue::from_int(0).0);
            let rid = self.b.call_helper(ACTOR_HELPER_ARR_GET, frame, rid_idx);
            for &(id, l_resume, _) in &self.coro_resume_points {
                let id_v = self.b.const_i64(RedValue::from_int(id).0);
                let l_next = self.b.new_label();
                self.b.branch_eq(rid, id_v, l_resume, l_next);
                self.b.bind_label(l_next);
            }
            self.b.mov(self.ret_val, self.nil);
            self.b.jump(self.ret_label);
        }

        self.b.bind_label(self.ret_label);
        self.b.ret(self.ret_val);
        let mut ir = self
            .b
            .build()
            .map_err(|e| RubyFrontendError::new(format!("IR build error: {e:?}")))?;
        if let (Some(l_fresh), Some(l_dispatch)) = (self.coro_fresh_label, self.coro_dispatch_label)
        {
            // Place the resume dispatcher right after entry and before l_fresh so every
            // dispatch -> l_resume jump is strictly forward (no spurious loop backedges).
            let fresh_pos = ir
                .insts
                .iter()
                .position(|i| *i == Inst::Label(l_fresh))
                .expect("fresh label missing");
            let disp_pos = ir
                .insts
                .iter()
                .position(|i| *i == Inst::Label(l_dispatch))
                .expect("dispatch label missing");
            let ret_pos = ir
                .insts
                .iter()
                .position(|i| *i == Inst::Label(self.ret_label))
                .expect("ret label missing");
            let dispatch_block: Vec<Inst> = ir.insts.drain(disp_pos..ret_pos).collect();
            let dispatch_len = dispatch_block.len() as u32;
            let shift_back = (disp_pos - fresh_pos) as u32;
            let fp = fresh_pos as u32;
            let dp = disp_pos as u32;
            let rp = ret_pos as u32;
            for r in &mut self.relocs {
                if r.inst_index >= fp && r.inst_index < dp {
                    r.inst_index += dispatch_len;
                } else if r.inst_index >= dp && r.inst_index < rp {
                    r.inst_index -= shift_back;
                }
            }
            ir.insts.splice(fresh_pos..fresh_pos, dispatch_block);
        }
        Ok((ir, self.relocs))
    }
}

fn lower_function(
    layout: &SlotLayout,
    def: &FnDef,
    current_class: Option<&str>,
) -> Result<IrFunction, RubyFrontendError> {
    lower_function_with_relocs(layout, def, current_class).map(|(ir, _)| ir)
}

fn lower_function_with_relocs(
    layout: &SlotLayout,
    def: &FnDef,
    current_class: Option<&str>,
) -> Result<(IrFunction, Vec<IrRelocation>), RubyFrontendError> {
    let mut lowerer = FnLowerer::new(layout, current_class.map(|s| s.to_string()));
    lowerer.in_class_method = is_class_method_name(&def.name);
    lowerer.current_fn_params = def.params.clone();
    lowerer.current_fn_kw_params = def.kw_params.clone();
    lowerer.current_super_target = def.super_target.clone();
    let is_coro = stmts_contain_receive(&def.body);
    if is_coro {
        let mut all_set = BTreeSet::new();
        if current_class.is_some() {
            all_set.insert("self".to_string());
        }
        for p in &def.params {
            all_set.insert(p.name.clone());
            if let Some(d) = &p.default {
                collect_all_locals_in_expr(d, &mut all_set);
            }
        }
        if let Some(rname) = &def.rest_param {
            all_set.insert(rname.clone());
        }
        for kp in &def.kw_params {
            all_set.insert(kp.name.clone());
            if let Some(d) = &kp.default {
                collect_all_locals_in_expr(d, &mut all_set);
            }
        }
        if let Some(krname) = &def.kw_rest_param {
            all_set.insert(krname.clone());
        }
        if let Some(bname) = &def.block_param {
            all_set.insert(bname.clone());
        }
        collect_all_locals_in_stmts(&def.body, &mut all_set);
        lowerer.begin_coroutine(all_set.into_iter().collect());
    }

    let fixed_offset = if current_class.is_some() {
        let self_v = lowerer.b.param(0);
        if lowerer.coro_enabled {
            let dst = lowerer.locals["self"];
            lowerer.b.mov(dst, self_v);
        } else {
            lowerer.locals.insert("self".to_string(), self_v);
        }
        1usize
    } else {
        0usize
    };

    let boxed_vars = match current_class {
        Some(cls) => layout
            .class_boxed
            .get(&(cls.to_string(), def.name.clone()))
            .cloned()
            .unwrap_or_default(),
        None => layout.fn_boxed.get(&def.name).cloned().unwrap_or_default(),
    };

    let all_param_specs: Vec<(&str, Option<&Expr>)> = def
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.default.as_ref()))
        .chain(def.rest_param.as_deref().map(|r| (r, None)))
        .chain(
            def.kw_params
                .iter()
                .map(|kp| (kp.name.as_str(), kp.default.as_ref())),
        )
        .chain(def.kw_rest_param.as_deref().map(|kr| (kr, None)))
        .collect();

    let mut bound_params = Vec::with_capacity(all_param_specs.len());
    for (idx, (pname, _)) in all_param_specs.iter().enumerate() {
        let native_idx = idx + fixed_offset;
        let pv = if native_idx < 2 {
            lowerer.b.param(native_idx as u8)
        } else {
            lowerer
                .b
                .call_helper(ACTOR_HELPER_POP_ARG, lowerer.zero, lowerer.zero)
        };
        let slot_v = if lowerer.coro_enabled {
            let dst = lowerer.locals[*pname];
            lowerer.b.mov(dst, pv);
            dst
        } else {
            lowerer.locals.insert((*pname).to_string(), pv);
            pv
        };
        bound_params.push(slot_v);
    }

    if let Some(bname) = &def.block_param {
        let bv = lowerer
            .b
            .call_helper(ACTOR_HELPER_BLOCK_CURRENT, lowerer.zero, lowerer.zero);
        if lowerer.coro_enabled {
            let dst = lowerer.locals[bname];
            lowerer.b.mov(dst, bv);
        } else {
            lowerer.locals.insert(bname.clone(), bv);
        }
    }

    let undef_v = lowerer.b.const_i64(RED_UNDEF);
    for ((_, default_opt), pv) in all_param_specs.iter().zip(bound_params.iter()) {
        if let Some(def_expr) = *default_opt {
            let l_default = lowerer.b.new_label();
            let l_ok = lowerer.b.new_label();
            lowerer.b.branch_eq(*pv, undef_v, l_default, l_ok);
            lowerer.b.bind_label(l_default);
            let dv = lowerer.lower_expr(def_expr)?;
            lowerer.b.mov(*pv, dv);
            lowerer.b.jump(l_ok);
            lowerer.b.bind_label(l_ok);
        }
    }

    // Box captured params & captured locals after resolving parameter defaults
    for (pname, _) in &all_param_specs {
        if boxed_vars.contains(*pname) {
            let pv = lowerer.locals[*pname];
            lowerer.box_param(pname, pv);
        }
    }
    if let Some(bname) = &def.block_param {
        if boxed_vars.contains(bname) {
            let bv = lowerer.locals[bname];
            lowerer.box_param(bname, bv);
        }
    }
    lowerer.prebox_locals(&boxed_vars);
    if !lowerer.coro_enabled {
        lowerer.known_ints = compute_known_int_locals(
            &def.body,
            &def.params,
            &def.kw_params,
            def.block_param.as_deref(),
            &boxed_vars,
        );
    }

    lowerer.finish_with_relocs(&def.body)
}

fn lower_closure_slot(
    layout: &SlotLayout,
    plan: &ClosurePlan,
) -> Result<IrFunction, RubyFrontendError> {
    lower_closure_slot_with_relocs(layout, plan).map(|(ir, _)| ir)
}

fn lower_closure_slot_with_relocs(
    layout: &SlotLayout,
    plan: &ClosurePlan,
) -> Result<(IrFunction, Vec<IrRelocation>), RubyFrontendError> {
    let mut lowerer = FnLowerer::new(layout, plan.current_class.clone());
    lowerer.in_class_method = plan.in_class_method;
    lowerer.in_closure = true;
    let closure_val = lowerer.b.param(0);
    let argc_raw = lowerer.b.param(1);

    for (idx, cap_name) in plan.captures.iter().enumerate() {
        let idx_v = lowerer.b.const_i64(RedValue::from_int(idx as i64).0);
        let cap_v = lowerer
            .b
            .call_helper(ACTOR_HELPER_CLOSURE_ENV_GET, closure_val, idx_v);
        lowerer.locals.insert(cap_name.clone(), cap_v);
        if cap_name != "self" {
            lowerer.boxed_locals.insert(cap_name.clone());
        }
    }

    let undef_v = lowerer.b.const_i64(RED_UNDEF);
    let mut param_vregs = Vec::with_capacity(plan.params.len());
    for (k, _p) in plan.params.iter().enumerate() {
        let k_v = lowerer.b.const_i64(RedValue::from_int(k as i64).0);
        let arg_v = lowerer.b.new_vreg();
        let l_pop = lowerer.b.new_label();
        let l_miss = lowerer.b.new_label();
        let l_next = lowerer.b.new_label();
        lowerer.b.branch_lt(k_v, argc_raw, l_pop, l_miss);
        lowerer.b.bind_label(l_pop);
        let popped = lowerer
            .b
            .call_helper(ACTOR_HELPER_POP_ARG, lowerer.zero, lowerer.zero);
        lowerer.b.mov(arg_v, popped);
        lowerer.b.jump(l_next);
        lowerer.b.bind_label(l_miss);
        lowerer.b.mov(arg_v, undef_v);
        lowerer.b.jump(l_next);
        lowerer.b.bind_label(l_next);
        param_vregs.push(arg_v);
    }

    // Collect or drain any excess positional arguments passed to this closure.
    let n_params_v = lowerer
        .b
        .const_i64(RedValue::from_int(plan.params.len() as i64).0);
    let drain_i = lowerer.b.new_vreg();
    lowerer.b.mov(drain_i, n_params_v);
    let extra_arr = if plan.rest_param.is_some() || plan.kw_rest_param.is_some() {
        Some(
            lowerer
                .b
                .call_helper(ACTOR_HELPER_ARR_NEW, lowerer.zero, lowerer.zero),
        )
    } else {
        None
    };
    let l_dhead = lowerer.b.new_label();
    let l_dbody = lowerer.b.new_label();
    let l_ddone = lowerer.b.new_label();
    lowerer.b.bind_label(l_dhead);
    lowerer.b.branch_lt(drain_i, argc_raw, l_dbody, l_ddone);
    lowerer.b.bind_label(l_dbody);
    let popped = lowerer
        .b
        .call_helper(ACTOR_HELPER_POP_ARG, lowerer.zero, lowerer.zero);
    if let Some(arr) = extra_arr {
        let _ = lowerer.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, popped);
    }
    let next_d = lowerer.b.add(drain_i, lowerer.two_raw);
    lowerer.b.mov(drain_i, next_d);
    lowerer.b.jump(l_dhead);
    lowerer.b.bind_label(l_ddone);

    if let Some(arr) = extra_arr {
        if let Some(krname) = &plan.kw_rest_param {
            let map_tag = lowerer
                .b
                .const_i64(RedValue::from_int(crate::value::RED_TYPE_MAP).0);
            let elen = lowerer.b.call_helper(ACTOR_HELPER_LEN, arr, lowerer.zero);
            let kw_v = lowerer.b.new_vreg();
            let rest_v = lowerer.b.new_vreg();
            let l_chk_last = lowerer.b.new_label();
            let l_empty = lowerer.b.new_label();
            let l_is_map = lowerer.b.new_label();
            let l_not_map = lowerer.b.new_label();
            let l_kdone = lowerer.b.new_label();
            lowerer.b.branch_lt(lowerer.one_raw, elen, l_chk_last, l_empty);
            lowerer.b.bind_label(l_chk_last);
            let last_idx = lowerer.b.sub(elen, lowerer.two_raw);
            let last_el = lowerer.b.call_helper(ACTOR_HELPER_ARR_GET, arr, last_idx);
            let last_t = lowerer
                .b
                .call_helper(ACTOR_HELPER_TYPE_OF, last_el, lowerer.zero);
            lowerer.b.branch_eq(last_t, map_tag, l_is_map, l_not_map);
            lowerer.b.bind_label(l_is_map);
            lowerer.b.mov(kw_v, last_el);
            let _ = lowerer
                .b
                .call_helper(ACTOR_HELPER_PUSH_ARG, last_idx, lowerer.zero);
            let sliced = lowerer
                .b
                .call_helper(ACTOR_HELPER_ARR_SLICE, arr, lowerer.one_raw);
            lowerer.b.mov(rest_v, sliced);
            lowerer.b.jump(l_kdone);
            lowerer.b.bind_label(l_not_map);
            let empty_m1 = lowerer
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, lowerer.zero, lowerer.zero);
            lowerer.b.mov(kw_v, empty_m1);
            lowerer.b.mov(rest_v, arr);
            lowerer.b.jump(l_kdone);
            lowerer.b.bind_label(l_empty);
            let empty_m2 = lowerer
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, lowerer.zero, lowerer.zero);
            lowerer.b.mov(kw_v, empty_m2);
            lowerer.b.mov(rest_v, arr);
            lowerer.b.jump(l_kdone);
            lowerer.b.bind_label(l_kdone);
            lowerer.locals.insert(krname.clone(), kw_v);
            if plan.boxed_vars.contains(krname) {
                lowerer.box_param(krname, kw_v);
            }
            if let Some(rname) = &plan.rest_param {
                lowerer.locals.insert(rname.clone(), rest_v);
                if plan.boxed_vars.contains(rname) {
                    lowerer.box_param(rname, rest_v);
                }
            }
        } else if let Some(rname) = &plan.rest_param {
            lowerer.locals.insert(rname.clone(), arr);
            if plan.boxed_vars.contains(rname) {
                lowerer.box_param(rname, arr);
            }
        }
    }

    for (p, pv) in plan.params.iter().zip(param_vregs.iter()) {
        let l_default = lowerer.b.new_label();
        let l_ok = lowerer.b.new_label();
        lowerer.b.branch_eq(*pv, undef_v, l_default, l_ok);
        lowerer.b.bind_label(l_default);
        if let Some(def_expr) = &p.default {
            let dv = lowerer.lower_expr(def_expr)?;
            lowerer.b.mov(*pv, dv);
        } else {
            lowerer.b.mov(*pv, lowerer.nil);
        }
        lowerer.b.jump(l_ok);
        lowerer.b.bind_label(l_ok);
        lowerer.locals.insert(p.name.clone(), *pv);
    }

    for p in &plan.params {
        if plan.boxed_vars.contains(&p.name) {
            let pv = lowerer.locals[&p.name];
            lowerer.box_param(&p.name, pv);
        }
    }
    lowerer.prebox_locals(&plan.boxed_vars);

    lowerer.finish_with_relocs(&plan.body)
}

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
