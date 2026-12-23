use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RubyFrontendError {
    pub message: String,
}

impl RubyFrontendError {
    pub(super) fn new(msg: impl Into<String>) -> Self {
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
pub(super) enum TokenKind {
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
pub(super) struct Token {
    pub(super) kind: TokenKind,
    pub(super) line: usize,
    pub(super) col: usize,
    pub(super) len: usize,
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
    pub(super) fn keyword_str(&self) -> Option<&'static str> {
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

pub(super) fn tokenize(source: &str) -> Result<Vec<Token>, RubyFrontendError> {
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
