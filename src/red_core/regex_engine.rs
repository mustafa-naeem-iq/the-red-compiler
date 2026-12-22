//! Zero-dependency pure-Rust regex engine for Red's first-class `Regexp` type.
//!
//! Supports literals, `.`, `^`, `$`, `\A`, `\z`, `\b`, `\d`/`\D`/`\w`/`\W`/`\s`/`\S`,
//! escaped meta-characters, character classes `[a-z]` / `[^...]`, alternation `|`,
//! capturing `(...)` and non-capturing `(?:...)` groups, greedy/lazy quantifiers
//! `*`, `+`, `?`, `*?`, `+?`, `??`, `{m}`, `{m,}`, `{m,n}` (and lazy forms),
//! flags `i` (case-insensitive) and `m` (dot matches `\n` and `^`/`$` match line bounds).
//! Bounded by step and recursion caps to prevent catastrophic backtracking DoS.

pub const FLAG_I: u8 = 1;
pub const FLAG_M: u8 = 2;

const MAX_STEPS: usize = 500_000;
const MAX_RECURSE: usize = 256;
const MAX_REPEAT: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchResult {
    pub full: (usize, usize),
    /// Capture groups 1..=num_captures (index 0 in `groups` corresponds to capture group 1).
    pub captures: Vec<Option<(usize, usize)>>,
}

#[derive(Clone, Debug)]
enum CharRange {
    Single(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

#[derive(Clone, Debug)]
enum Atom {
    Literal(char),
    Dot,
    AnchorStart,
    AnchorEnd,
    AnchorAbsStart,
    AnchorAbsEnd,
    WordBoundary,
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
    Class {
        negated: bool,
        items: Vec<CharRange>,
    },
    Group {
        capture_idx: Option<usize>,
        alts: Vec<Vec<Node>>,
    },
}

#[derive(Clone, Debug)]
struct Node {
    atom: Atom,
    min: usize,
    max: Option<usize>,
    lazy: bool,
}

#[derive(Clone, Debug)]
pub struct Regex {
    alts: Vec<Vec<Node>>,
    num_captures: usize,
    flags: u8,
}

pub fn parse_flags_str(flags: &str) -> Result<u8, String> {
    let mut out = 0u8;
    for ch in flags.chars() {
        match ch {
            'i' => out |= FLAG_I,
            'm' => out |= FLAG_M,
            _ => return Err(format!("unknown regex flag '{ch}'")),
        }
    }
    Ok(out)
}

pub fn flags_to_string(flags: u8) -> String {
    let mut s = String::new();
    if flags & FLAG_I != 0 {
        s.push('i');
    }
    if flags & FLAG_M != 0 {
        s.push('m');
    }
    s
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[inline]
fn chars_eq(a: char, b: char, icase: bool) -> bool {
    if a == b {
        return true;
    }
    if icase {
        a.to_ascii_lowercase() == b.to_ascii_lowercase()
    } else {
        false
    }
}

fn match_char_range(item: &CharRange, ch: char, icase: bool) -> bool {
    match *item {
        CharRange::Single(c) => chars_eq(c, ch, icase),
        CharRange::Range(lo, hi) => {
            if lo <= ch && ch <= hi {
                true
            } else if icase {
                let lc = ch.to_ascii_lowercase();
                let uc = ch.to_ascii_uppercase();
                (lo <= lc && lc <= hi) || (lo <= uc && uc <= hi)
            } else {
                false
            }
        }
        CharRange::Digit => ch.is_ascii_digit(),
        CharRange::NonDigit => !ch.is_ascii_digit(),
        CharRange::Word => is_word_char(ch),
        CharRange::NonWord => !is_word_char(ch),
        CharRange::Space => ch.is_ascii_whitespace(),
        CharRange::NonSpace => !ch.is_ascii_whitespace(),
    }
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    num_captures: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            num_captures: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_alts(&mut self, stop_paren: bool) -> Result<Vec<Vec<Node>>, String> {
        let mut alts = Vec::new();
        loop {
            let seq = self.parse_seq(stop_paren)?;
            alts.push(seq);
            if self.eat('|') {
                continue;
            }
            break;
        }
        Ok(alts)
    }

    fn parse_seq(&mut self, stop_paren: bool) -> Result<Vec<Node>, String> {
        let mut nodes = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' {
                break;
            }
            if ch == ')' {
                if stop_paren {
                    break;
                } else {
                    return Err("unmatched ')' in regex".to_string());
                }
            }
            let atom = self.parse_atom()?;
            let (min, max, lazy) = self.parse_quantifier()?;
            nodes.push(Node {
                atom,
                min,
                max,
                lazy,
            });
        }
        Ok(nodes)
    }

    fn parse_atom(&mut self) -> Result<Atom, String> {
        let ch = self
            .bump()
            .ok_or_else(|| "unexpected end of regex".to_string())?;
        match ch {
            '.' => Ok(Atom::Dot),
            '^' => Ok(Atom::AnchorStart),
            '$' => Ok(Atom::AnchorEnd),
            '\\' => self.parse_escape(),
            '[' => self.parse_class(),
            '(' => {
                let capture_idx = if self.peek() == Some('?') {
                    let rest = &self.src[self.pos..];
                    if rest.starts_with("?:") {
                        self.pos += 2;
                        None
                    } else {
                        return Err("unsupported regex group syntax".to_string());
                    }
                } else {
                    self.num_captures += 1;
                    Some(self.num_captures - 1)
                };
                let alts = self.parse_alts(true)?;
                if !self.eat(')') {
                    return Err("unclosed '(' in regex".to_string());
                }
                Ok(Atom::Group { capture_idx, alts })
            }
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{ch}' in regex")),
            other => Ok(Atom::Literal(other)),
        }
    }

    fn parse_escape(&mut self) -> Result<Atom, String> {
        let ch = self
            .bump()
            .ok_or_else(|| "trailing '\\' in regex".to_string())?;
        match ch {
            'd' => Ok(Atom::Digit),
            'D' => Ok(Atom::NonDigit),
            'w' => Ok(Atom::Word),
            'W' => Ok(Atom::NonWord),
            's' => Ok(Atom::Space),
            'S' => Ok(Atom::NonSpace),
            'A' => Ok(Atom::AnchorAbsStart),
            'z' | 'Z' => Ok(Atom::AnchorAbsEnd),
            'b' => Ok(Atom::WordBoundary),
            'n' => Ok(Atom::Literal('\n')),
            'r' => Ok(Atom::Literal('\r')),
            't' => Ok(Atom::Literal('\t')),
            '0' => Ok(Atom::Literal('\0')),
            other => Ok(Atom::Literal(other)),
        }
    }

    fn parse_class_escape(&mut self) -> Result<CharRange, String> {
        let ch = self
            .bump()
            .ok_or_else(|| "trailing '\\' in character class".to_string())?;
        match ch {
            'd' => Ok(CharRange::Digit),
            'D' => Ok(CharRange::NonDigit),
            'w' => Ok(CharRange::Word),
            'W' => Ok(CharRange::NonWord),
            's' => Ok(CharRange::Space),
            'S' => Ok(CharRange::NonSpace),
            'n' => Ok(CharRange::Single('\n')),
            'r' => Ok(CharRange::Single('\r')),
            't' => Ok(CharRange::Single('\t')),
            '0' => Ok(CharRange::Single('\0')),
            other => Ok(CharRange::Single(other)),
        }
    }

    fn parse_class(&mut self) -> Result<Atom, String> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(ch) = self.peek() else {
                return Err("unclosed '[' in regex".to_string());
            };
            if ch == ']' && !first {
                self.bump();
                break;
            }
            first = false;
            if ch == '\\' {
                self.bump();
                let item = self.parse_class_escape()?;
                if let CharRange::Single(start) = item {
                    if self.peek() == Some('-') {
                        let save = self.pos;
                        self.bump();
                        if let Some(end_ch) = self.peek() {
                            if end_ch != ']' {
                                let end = if end_ch == '\\' {
                                    self.bump();
                                    match self.parse_class_escape()? {
                                        CharRange::Single(c) => c,
                                        other => {
                                            items.push(CharRange::Single(start));
                                            items.push(CharRange::Single('-'));
                                            items.push(other);
                                            continue;
                                        }
                                    }
                                } else {
                                    self.bump().unwrap()
                                };
                                if start > end {
                                    return Err("invalid range in character class".to_string());
                                }
                                items.push(CharRange::Range(start, end));
                                continue;
                            }
                        }
                        self.pos = save;
                    }
                }
                items.push(item);
            } else {
                let start = self.bump().unwrap();
                if self.peek() == Some('-') {
                    let save = self.pos;
                    self.bump();
                    if let Some(end_ch) = self.peek() {
                        if end_ch != ']' {
                            let end = if end_ch == '\\' {
                                self.bump();
                                match self.parse_class_escape()? {
                                    CharRange::Single(c) => c,
                                    other => {
                                        items.push(CharRange::Single(start));
                                        items.push(CharRange::Single('-'));
                                        items.push(other);
                                        continue;
                                    }
                                }
                            } else {
                                self.bump().unwrap()
                            };
                            if start > end {
                                return Err("invalid range in character class".to_string());
                            }
                            items.push(CharRange::Range(start, end));
                            continue;
                        }
                    }
                    self.pos = save;
                }
                items.push(CharRange::Single(start));
            }
        }
        Ok(Atom::Class { negated, items })
    }

    fn parse_quantifier(&mut self) -> Result<(usize, Option<usize>, bool), String> {
        let Some(ch) = self.peek() else {
            return Ok((1, Some(1), false));
        };
        let (min, max) = match ch {
            '*' => {
                self.bump();
                (0, None)
            }
            '+' => {
                self.bump();
                (1, None)
            }
            '?' => {
                self.bump();
                (0, Some(1))
            }
            '{' => {
                if let Some(q) = self.try_parse_brace_quantifier()? {
                    q
                } else {
                    return Ok((1, Some(1), false));
                }
            }
            _ => return Ok((1, Some(1), false)),
        };
        let lazy = self.eat('?');
        Ok((min, max, lazy))
    }

    fn try_parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let save = self.pos;
        self.bump(); // consume '{'
        let min_str = self.take_digits();
        if min_str.is_empty() {
            self.pos = save;
            return Ok(None);
        }
        let min = min_str
            .parse::<usize>()
            .map_err(|_| "quantifier overflow".to_string())?;
        if min > MAX_REPEAT {
            return Err("quantifier bound too large".to_string());
        }
        let max = if self.eat(',') {
            let max_str = self.take_digits();
            if max_str.is_empty() {
                None
            } else {
                let m = max_str
                    .parse::<usize>()
                    .map_err(|_| "quantifier overflow".to_string())?;
                if m > MAX_REPEAT {
                    return Err("quantifier bound too large".to_string());
                }
                if m < min {
                    return Err("invalid quantifier range {m,n} with n < m".to_string());
                }
                Some(m)
            }
        } else {
            Some(min)
        };
        if !self.eat('}') {
            self.pos = save;
            return Ok(None);
        }
        Ok(Some((min, max)))
    }

    fn take_digits(&mut self) -> &'a str {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        &self.src[start..self.pos]
    }
}

struct Matcher<'a> {
    text: &'a str,
    icase: bool,
    dotall: bool,
    steps: usize,
    depth: usize,
}

impl<'a> Matcher<'a> {
    fn tick(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err("regex execution step limit exceeded".to_string());
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_RECURSE {
            return Err("regex recursion limit exceeded".to_string());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn match_single_char_atom(&self, atom: &Atom, pos: usize) -> Option<usize> {
        let ch = self.text[pos..].chars().next()?;
        let ok = match atom {
            Atom::Literal(c) => chars_eq(*c, ch, self.icase),
            Atom::Dot => self.dotall || ch != '\n',
            Atom::Digit => ch.is_ascii_digit(),
            Atom::NonDigit => !ch.is_ascii_digit(),
            Atom::Word => is_word_char(ch),
            Atom::NonWord => !is_word_char(ch),
            Atom::Space => ch.is_ascii_whitespace(),
            Atom::NonSpace => !ch.is_ascii_whitespace(),
            Atom::Class { negated, items } => {
                let hit = items
                    .iter()
                    .any(|it| match_char_range(it, ch, self.icase));
                if *negated { !hit } else { hit }
            }
            _ => return None,
        };
        if ok {
            Some(pos + ch.len_utf8())
        } else {
            None
        }
    }

    fn match_anchor(&self, atom: &Atom, pos: usize) -> bool {
        let bytes = self.text.as_bytes();
        match atom {
            Atom::AnchorAbsStart => pos == 0,
            Atom::AnchorAbsEnd => pos == bytes.len(),
            Atom::AnchorStart => pos == 0 || (self.dotall && bytes[pos - 1] == b'\n'),
            Atom::AnchorEnd => pos == bytes.len() || (self.dotall && bytes[pos] == b'\n'),
            Atom::WordBoundary => {
                let prev_w = self.text[..pos]
                    .chars()
                    .next_back()
                    .map(is_word_char)
                    .unwrap_or(false);
                let next_w = self.text[pos..]
                    .chars()
                    .next()
                    .map(is_word_char)
                    .unwrap_or(false);
                prev_w != next_w
            }
            _ => false,
        }
    }

    fn match_alts(
        &mut self,
        alts: &[Vec<Node>],
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        cont: &dyn Fn(&mut Self, usize, &mut [Option<(usize, usize)>]) -> Result<Option<usize>, String>,
    ) -> Result<Option<usize>, String> {
        self.enter()?;
        let saved = caps.to_vec();
        let mut res = Ok(None);
        for alt in alts {
            caps.copy_from_slice(&saved);
            match self.match_seq(alt, 0, pos, caps, cont) {
                Ok(Some(end_pos)) => {
                    res = Ok(Some(end_pos));
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        if matches!(res, Ok(None)) {
            caps.copy_from_slice(&saved);
        }
        self.leave();
        res
    }

    fn match_seq(
        &mut self,
        seq: &[Node],
        idx: usize,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        cont: &dyn Fn(&mut Self, usize, &mut [Option<(usize, usize)>]) -> Result<Option<usize>, String>,
    ) -> Result<Option<usize>, String> {
        self.tick()?;
        if idx >= seq.len() {
            return cont(self, pos, caps);
        }
        let node = &seq[idx];
        let rest_cont = |m: &mut Self, p: usize, c: &mut [Option<(usize, usize)>]| {
            m.match_seq(seq, idx + 1, p, c, cont)
        };
        self.match_repeat(node, 0, pos, pos, caps, &rest_cont)
    }

    fn match_atom_once(
        &mut self,
        atom: &Atom,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        cont: &dyn Fn(&mut Self, usize, &mut [Option<(usize, usize)>]) -> Result<Option<usize>, String>,
    ) -> Result<Option<usize>, String> {
        match atom {
            Atom::AnchorStart
            | Atom::AnchorEnd
            | Atom::AnchorAbsStart
            | Atom::AnchorAbsEnd
            | Atom::WordBoundary => {
                if self.match_anchor(atom, pos) {
                    cont(self, pos, caps)
                } else {
                    Ok(None)
                }
            }
            Atom::Group { capture_idx, alts } => {
                let start_pos = pos;
                let cap_idx = *capture_idx;
                let group_cont =
                    |m: &mut Self, end_pos: usize, c: &mut [Option<(usize, usize)>]| {
                        let prev = cap_idx.and_then(|i| {
                            let old = c[i];
                            c[i] = Some((start_pos, end_pos));
                            Some((i, old))
                        });
                        let r = cont(m, end_pos, c);
                        if matches!(r, Ok(None)) {
                            if let Some((i, old)) = prev {
                                c[i] = old;
                            }
                        }
                        r
                    };
                self.match_alts(alts, pos, caps, &group_cont)
            }
            _ => {
                if let Some(next_pos) = self.match_single_char_atom(atom, pos) {
                    cont(self, next_pos, caps)
                } else {
                    Ok(None)
                }
            }
        }
    }

    fn match_repeat(
        &mut self,
        node: &Node,
        count: usize,
        pos: usize,
        prev_pos: usize,
        caps: &mut [Option<(usize, usize)>],
        cont: &dyn Fn(&mut Self, usize, &mut [Option<(usize, usize)>]) -> Result<Option<usize>, String>,
    ) -> Result<Option<usize>, String> {
        self.tick()?;
        // Fast path for non-group single-char repeats (avoids deep recursion on long strings).
        if node.max != Some(1) || node.min != 1 {
            if !matches!(node.atom, Atom::Group { .. } | Atom::AnchorStart | Atom::AnchorEnd | Atom::AnchorAbsStart | Atom::AnchorAbsEnd | Atom::WordBoundary) {
                let mut positions = Vec::new();
                let mut cur = pos;
                let limit = node.max.unwrap_or(self.text.len() - pos + 1);
                positions.push(cur);
                while positions.len() - 1 < limit {
                    self.tick()?;
                    if let Some(nxt) = self.match_single_char_atom(&node.atom, cur) {
                        positions.push(nxt);
                        cur = nxt;
                    } else {
                        break;
                    }
                }
                let max_c = positions.len() - 1;
                if max_c < node.min {
                    return Ok(None);
                }
                if node.lazy {
                    for c in node.min..=max_c {
                        if let Some(end) = cont(self, positions[c], caps)? {
                            return Ok(Some(end));
                        }
                    }
                } else {
                    for c in (node.min..=max_c).rev() {
                        if let Some(end) = cont(self, positions[c], caps)? {
                            return Ok(Some(end));
                        }
                    }
                }
                return Ok(None);
            }
        }

        // Exact 1..=1 fast path
        if node.min == 1 && node.max == Some(1) {
            return self.match_atom_once(&node.atom, pos, caps, cont);
        }

        // General recursive quantifier for groups and anchors.
        let can_stop = count >= node.min;
        let can_more = node.max.map(|m| count < m).unwrap_or(true)
            && (count == 0 || count < node.min || pos != prev_pos);

        if node.lazy {
            if can_stop {
                let saved = caps.to_vec();
                if let Some(end) = cont(self, pos, caps)? {
                    return Ok(Some(end));
                }
                caps.copy_from_slice(&saved);
            }
            if can_more {
                self.enter()?;
                let r = self.match_atom_once(&node.atom, pos, caps, &|m, next_pos, c| {
                    m.match_repeat(node, count + 1, next_pos, pos, c, cont)
                });
                self.leave();
                return r;
            }
            Ok(None)
        } else {
            if can_more {
                let saved = caps.to_vec();
                self.enter()?;
                let r = self.match_atom_once(&node.atom, pos, caps, &|m, next_pos, c| {
                    m.match_repeat(node, count + 1, next_pos, pos, c, cont)
                });
                self.leave();
                match r {
                    Ok(Some(end)) => return Ok(Some(end)),
                    Ok(None) => caps.copy_from_slice(&saved),
                    Err(e) => return Err(e),
                }
            }
            if can_stop {
                cont(self, pos, caps)
            } else {
                Ok(None)
            }
        }
    }
}

impl Regex {
    pub fn compile(pattern: &str, flags: u8) -> Result<Self, String> {
        let mut p = Parser::new(pattern);
        let alts = p.parse_alts(false)?;
        if p.pos != pattern.len() {
            return Err("unexpected trailing pattern characters".to_string());
        }
        Ok(Self {
            alts,
            num_captures: p.num_captures,
            flags,
        })
    }

    pub fn num_captures(&self) -> usize {
        self.num_captures
    }

    pub fn find(&self, text: &str) -> Result<Option<MatchResult>, String> {
        self.find_from(text, 0)
    }

    pub fn find_from(&self, text: &str, start_byte: usize) -> Result<Option<MatchResult>, String> {
        if start_byte > text.len() {
            return Ok(None);
        }
        let mut pos = start_byte;
        loop {
            let mut matcher = Matcher {
                text,
                icase: (self.flags & FLAG_I) != 0,
                dotall: (self.flags & FLAG_M) != 0,
                steps: 0,
                depth: 0,
            };
            let mut caps = vec![None; self.num_captures];
            let accept = |_: &mut Matcher<'_>,
                          end_pos: usize,
                          _: &mut [Option<(usize, usize)>]|
             -> Result<Option<usize>, String> { Ok(Some(end_pos)) };
            if let Some(end_pos) = matcher.match_alts(&self.alts, pos, &mut caps, &accept)? {
                return Ok(Some(MatchResult {
                    full: (pos, end_pos),
                    captures: caps,
                }));
            }
            if pos >= text.len() {
                break;
            }
            let ch = text[pos..].chars().next().unwrap();
            pos += ch.len_utf8();
        }
        Ok(None)
    }

    pub fn scan(&self, text: &str) -> Result<Vec<MatchResult>, String> {
        let mut results = Vec::new();
        let mut pos = 0usize;
        while pos <= text.len() {
            match self.find_from(text, pos)? {
                Some(m) => {
                    let next = if m.full.1 > m.full.0 {
                        m.full.1
                    } else if m.full.0 < text.len() {
                        m.full.0 + text[m.full.0..].chars().next().unwrap().len_utf8()
                    } else {
                        text.len() + 1
                    };
                    results.push(m);
                    pos = next;
                }
                None => break,
            }
        }
        Ok(results)
    }

    pub fn replace_first(&self, text: &str, replacement: &str) -> Result<String, String> {
        let Some(m) = self.find(text)? else {
            return Ok(text.to_string());
        };
        let mut out = String::with_capacity(text.len() + replacement.len());
        out.push_str(&text[..m.full.0]);
        expand_replacement(text, &m, replacement, &mut out);
        out.push_str(&text[m.full.1..]);
        Ok(out)
    }

    pub fn replace_all(&self, text: &str, replacement: &str) -> Result<String, String> {
        let matches = self.scan(text)?;
        if matches.is_empty() {
            return Ok(text.to_string());
        }
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        for m in matches {
            if m.full.0 > cursor {
                out.push_str(&text[cursor..m.full.0]);
            }
            expand_replacement(text, &m, replacement, &mut out);
            cursor = m.full.1;
        }
        if cursor < text.len() {
            out.push_str(&text[cursor..]);
        }
        Ok(out)
    }
}

fn expand_replacement(text: &str, m: &MatchResult, rep: &str, out: &mut String) {
    let mut chars = rep.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some('&') | Some('0') => {
                    chars.next();
                    out.push_str(&text[m.full.0..m.full.1]);
                }
                Some(d) if d.is_ascii_digit() => {
                    chars.next();
                    let idx = (d as usize) - ('1' as usize);
                    if let Some(Some((s, e))) = m.captures.get(idx) {
                        out.push_str(&text[*s..*e]);
                    }
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
}
