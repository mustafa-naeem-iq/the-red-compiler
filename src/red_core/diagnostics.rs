use std::fmt::Write as _;

/// 1-based source location span for compiler and runtime diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSpan {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub len: usize,
}

/// Single frame in a runtime actor stack backtrace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktraceFrame {
    pub name: String,
    pub file: String,
    pub line: usize,
}

/// Structured `rustc`-style diagnostic payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub message: String,
    pub span: Option<SourceSpan>,
    pub source_line: Option<String>,
    pub label: Option<String>,
    pub help: Option<String>,
    pub backtrace: Vec<BacktraceFrame>,
}

impl Diagnostic {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            span: None,
            source_line: None,
            label: None,
            help: None,
            backtrace: Vec::new(),
        }
    }

    pub fn with_span(mut self, span: SourceSpan) -> Self {
        self.span = Some(span);
        self
    }

    pub fn with_source_line(mut self, line: impl Into<String>) -> Self {
        self.source_line = Some(line.into());
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    pub fn with_backtrace(mut self, backtrace: Vec<BacktraceFrame>) -> Self {
        self.backtrace = backtrace;
        self
    }

    pub fn render(&self) -> String {
        render_diagnostic(self, stderr_supports_color())
    }

    pub fn render_colored(&self, color: bool) -> String {
        render_diagnostic(self, color)
    }
}

/// Maps concatenated source line numbers (1-based) back to their original file,
/// line number, and source text across `require_relative` merges.
#[derive(Clone, Debug, Default)]
pub struct SourceMap {
    files: Vec<String>,
    lines: Vec<(u32, u32, String)>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_single(file: impl Into<String>, source: &str) -> Self {
        let mut sm = Self::new();
        let file_idx = sm.add_file(file.into());
        for (i, line) in source.split('\n').enumerate() {
            let clean = line.strip_suffix('\r').unwrap_or(line);
            sm.push_line(file_idx, i + 1, clean);
        }
        sm
    }

    pub fn add_file(&mut self, file: String) -> u32 {
        let idx = self.files.len() as u32;
        self.files.push(file);
        idx
    }

    pub fn push_line(&mut self, file_idx: u32, orig_line: usize, text: &str) {
        self.lines
            .push((file_idx, orig_line as u32, text.to_string()));
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn lookup(&self, concat_line: usize) -> Option<(&str, usize, &str)> {
        if concat_line == 0 {
            return None;
        }
        let (file_idx, orig_line, text) = self.lines.get(concat_line - 1)?;
        let file = self.files.get(*file_idx as usize)?.as_str();
        Some((file, *orig_line as usize, text.as_str()))
    }
}

/// Returns `true` if stderr is an interactive TTY and `NO_COLOR` is not set.
pub fn stderr_supports_color() -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    unsafe { crate::sys::os::isatty(2) != 0 }
}

/// Renders a diagnostic in `rustc`-style with optional ANSI styling.
pub fn render_diagnostic(diag: &Diagnostic, color: bool) -> String {
    let (bold_red, bold_blue, bold_cyan, bold, reset) = if color {
        ("\x1b[1;31m", "\x1b[1;34m", "\x1b[1;36m", "\x1b[1m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{bold_red}error[{}]{reset}{bold}: {}{reset}",
        diag.code, diag.message
    );

    if let Some(span) = &diag.span {
        let line_num = span.line.max(1);
        let col_num = span.col.max(1);
        let caret_len = span.len.max(1);
        let line_str = line_num.to_string();
        let gutter = line_str.len();
        let pad = " ".repeat(gutter);

        let _ = writeln!(
            out,
            "{pad}{bold_blue}-->{reset} {}:{line_num}:{col_num}",
            span.file
        );

        if let Some(src_line) = &diag.source_line {
            let _ = writeln!(out, "{pad} {bold_blue}|{reset}");
            let _ = writeln!(out, "{bold_blue}{line_str} |{reset} {src_line}");

            let mut caret_pad = String::new();
            for ch in src_line.chars().take(col_num.saturating_sub(1)) {
                if ch == '\t' {
                    caret_pad.push('\t');
                } else {
                    caret_pad.push(' ');
                }
            }
            let carets = if caret_len == 1 {
                "^".to_string()
            } else {
                format!("^{}", "~".repeat(caret_len - 1))
            };
            if let Some(label) = &diag.label {
                let _ = writeln!(
                    out,
                    "{pad} {bold_blue}|{reset} {caret_pad}{bold_red}{carets} {label}{reset}"
                );
            } else {
                let _ = writeln!(
                    out,
                    "{pad} {bold_blue}|{reset} {caret_pad}{bold_red}{carets}{reset}"
                );
            }
            if diag.help.is_some() {
                let _ = writeln!(out, "{pad} {bold_blue}|{reset}");
            }
        }
    }

    if let Some(help) = &diag.help {
        let gutter = diag
            .span
            .as_ref()
            .map(|s| s.line.max(1).to_string().len())
            .unwrap_or(1);
        let pad = " ".repeat(gutter);
        let _ = writeln!(out, "{pad} {bold_blue}={reset} {bold_cyan}help{reset}: {help}");
    }

    if !diag.backtrace.is_empty() {
        let _ = writeln!(out, "{bold}stack backtrace:{reset}");
        for (i, frame) in diag.backtrace.iter().enumerate() {
            if frame.line > 0 {
                let _ = writeln!(out, "   {i}: {} ({}:{})", frame.name, frame.file, frame.line);
            } else {
                let _ = writeln!(out, "   {i}: {} ({})", frame.name, frame.file);
            }
        }
    }

    out.trim_end_matches('\n').to_string()
}
