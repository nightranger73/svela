use crate::config::ThemePalette;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxLang {
    Plain,
    Diff,
    Rust,
    C,
    Python,
    JavaScript,
    Bash,
    Toml,
    Json,
    Yaml,
    Sql,
    Html,
    Css,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    None,
    Added,
    Removed,
    Hunk,
    FileHeader,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSpan {
    pub text: String,
    pub color: [u8; 3],
    pub bold: bool,
}

impl SyntaxLang {
    pub fn from_path_and_lines(path: &Path, lines: &[String]) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let by_ext = match ext.as_str() {
            "diff" | "patch" => Self::Diff,
            "rs" => Self::Rust,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Self::C,
            "py" | "pyi" => Self::Python,
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" => Self::JavaScript,
            "sh" | "bash" | "zsh" | "ksh" | "env" => Self::Bash,
            "toml" => Self::Toml,
            "json" | "jsonc" => Self::Json,
            "yml" | "yaml" => Self::Yaml,
            "sql" => Self::Sql,
            "html" | "htm" | "xml" | "svg" => Self::Html,
            "css" | "scss" | "less" => Self::Css,
            _ => Self::Plain,
        };
        if by_ext != Self::Plain {
            return by_ext;
        }

        // Check special filenames (Makefile, PKGBUILD, .bashrc, etc.)
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let lower = name.to_ascii_lowercase();
            if lower == "pkgbuild"
                || lower.ends_with("bashrc")
                || lower.ends_with("zshrc")
                || lower == "profile"
            {
                return Self::Bash;
            }
        }

        // Auto-detect unified diff (e.g. `git diff | sv`)
        if looks_like_diff(lines) {
            return Self::Diff;
        }

        // Auto-detect shebang for extensionless scripts
        if let Some(first) = lines.first() {
            if first.starts_with("#!") {
                if first.contains("python") {
                    return Self::Python;
                }
                if first.contains("node") || first.contains("deno") || first.contains("bun") {
                    return Self::JavaScript;
                }
                if first.contains("sh") || first.contains("bash") || first.contains("zsh") {
                    return Self::Bash;
                }
            }
        }

        Self::Plain
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::Diff => Some("Diff"),
            Self::Rust => Some("Rust"),
            Self::C => Some("C/C++"),
            Self::Python => Some("Python"),
            Self::JavaScript => Some("JS/TS"),
            Self::Bash => Some("Shell"),
            Self::Toml => Some("TOML"),
            Self::Json => Some("JSON"),
            Self::Yaml => Some("YAML"),
            Self::Sql => Some("SQL"),
            Self::Html => Some("HTML/XML"),
            Self::Css => Some("CSS"),
        }
    }
}

pub fn looks_like_diff(lines: &[String]) -> bool {
    let mut markers = 0usize;
    for line in lines.iter().take(48) {
        if line.starts_with("diff --git ") {
            return true;
        }
        if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("@@ -") {
            markers += 1;
            if markers >= 2 {
                return true;
            }
        }
    }
    false
}

pub fn diff_line_kind(lang: SyntaxLang, line: &str) -> DiffLineKind {
    if lang != SyntaxLang::Diff {
        return DiffLineKind::None;
    }
    if line.starts_with("@@ ") {
        DiffLineKind::Hunk
    } else if line.starts_with("diff --git ")
        || line.starts_with("index ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
    {
        DiffLineKind::FileHeader
    } else if line.starts_with('+') {
        DiffLineKind::Added
    } else if line.starts_with('-') {
        DiffLineKind::Removed
    } else {
        DiffLineKind::None
    }
}

pub fn highlight_line(lang: SyntaxLang, line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    if line.is_empty() {
        return Vec::new();
    }
    match lang {
        SyntaxLang::Plain => vec![HighlightSpan {
            text: line.to_string(),
            color: palette.fg,
            bold: false,
        }],
        SyntaxLang::Diff => highlight_diff_line(line, palette),
        SyntaxLang::Toml => highlight_toml_line(line, palette),
        SyntaxLang::Yaml => highlight_yaml_line(line, palette),
        SyntaxLang::Json => highlight_json_line(line, palette),
        SyntaxLang::Html => highlight_html_line(line, palette),
        SyntaxLang::Css => highlight_css_line(line, palette),
        SyntaxLang::Rust
        | SyntaxLang::C
        | SyntaxLang::Python
        | SyntaxLang::JavaScript
        | SyntaxLang::Bash
        | SyntaxLang::Sql => highlight_code_line(lang, line, palette),
    }
}

fn highlight_diff_line(line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let (color, bold) = match diff_line_kind(SyntaxLang::Diff, line) {
        DiffLineKind::Hunk => (palette.accent, true),
        DiffLineKind::FileHeader => (palette.ansi[6], true),
        DiffLineKind::Added => (palette.ansi[2], false),
        DiffLineKind::Removed => (palette.ansi[1], false),
        DiffLineKind::None => (palette.fg, false),
    };
    vec![HighlightSpan {
        text: line.to_string(),
        color,
        bold,
    }]
}

fn highlight_toml_line(line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![span(line, palette.muted, false)];
    }
    if trimmed.starts_with('[') {
        return vec![span(line, palette.accent, true)];
    }
    if let Some(eq_idx) = line.find('=') {
        let mut out = vec![
            span(&line[..eq_idx], palette.ansi[6], false),
            span("=", palette.muted, false),
        ];
        out.extend(highlight_value_expr(&line[eq_idx + 1..], '#', palette));
        return out;
    }
    highlight_value_expr(line, '#', palette)
}

fn highlight_yaml_line(line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![span(line, palette.muted, false)];
    }
    if trimmed == "---" || trimmed == "..." {
        return vec![span(line, palette.accent, true)];
    }
    if let Some(colon_idx) = line.find(':') {
        let before = &line[..colon_idx];
        let after = &line[colon_idx + 1..];
        if !before.contains('"') && !before.contains('\'') && (after.is_empty() || after.starts_with(' ')) {
            let mut out = vec![
                span(before, palette.ansi[6], false),
                span(":", palette.muted, false),
            ];
            out.extend(highlight_value_expr(after, '#', palette));
            return out;
        }
    }
    highlight_value_expr(line, '#', palette)
}

fn highlight_json_line(line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < len {
        let ch = chars[i];
        if ch == '"' {
            let start = i;
            i += 1;
            let mut esc = false;
            while i < len {
                if esc {
                    esc = false;
                } else if chars[i] == '\\' {
                    esc = true;
                } else if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            let mut j = i;
            while j < len && chars[j].is_ascii_whitespace() {
                j += 1;
            }
            let is_key = j < len && chars[j] == ':';
            let color = if is_key { palette.ansi[6] } else { palette.ansi[2] };
            out.push(HighlightSpan { text, color, bold: false });
            continue;
        }
        if ch.is_ascii_digit() || (ch == '-' && i + 1 < len && chars[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < len
                && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | 'e' | 'E' | '+' | '-'))
            {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[3],
                bold: false,
            });
            continue;
        }
        if ch.is_ascii_alphabetic() {
            let start = i;
            while i < len && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let color = match word.as_str() {
                "true" | "false" | "null" => palette.ansi[5],
                _ => palette.fg,
            };
            out.push(HighlightSpan {
                text: word,
                color,
                bold: color == palette.ansi[5],
            });
            continue;
        }
        let color = if matches!(ch, '{' | '}' | '[' | ']' | ':' | ',') {
            palette.muted
        } else {
            palette.fg
        };
        push_char_span(&mut out, ch, color, false);
        i += 1;
    }
    out
}

fn highlight_html_line(line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out = Vec::new();
    let mut in_tag = false;

    while i < len {
        if i + 3 < len
            && chars[i] == '<'
            && chars[i + 1] == '!'
            && chars[i + 2] == '-'
            && chars[i + 3] == '-'
        {
            let start = i;
            i += 4;
            while i + 2 < len && !(chars[i] == '-' && chars[i + 1] == '-' && chars[i + 2] == '>') {
                i += 1;
            }
            if i + 2 < len {
                i += 3;
            } else {
                i = len;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.muted,
                bold: false,
            });
            continue;
        }
        let ch = chars[i];
        if ch == '<' {
            in_tag = true;
            push_char_span(&mut out, '<', palette.muted, false);
            i += 1;
            if i < len && matches!(chars[i], '/' | '!' | '?') {
                push_char_span(&mut out, chars[i], palette.muted, false);
                i += 1;
            }
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_' | ':')) {
                i += 1;
            }
            if i > start {
                out.push(HighlightSpan {
                    text: chars[start..i].iter().collect(),
                    color: palette.accent,
                    bold: true,
                });
            }
            continue;
        }
        if ch == '>' && in_tag {
            in_tag = false;
            push_char_span(&mut out, '>', palette.muted, false);
            i += 1;
            continue;
        }
        if in_tag && (ch == '"' || ch == '\'') {
            let quote = ch;
            let start = i;
            i += 1;
            while i < len && chars[i] != quote {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[2],
                bold: false,
            });
            continue;
        }
        if in_tag && (ch.is_ascii_alphabetic() || ch == '_') {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_' | ':')) {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[3],
                bold: false,
            });
            continue;
        }
        push_char_span(&mut out, ch, palette.fg, false);
        i += 1;
    }
    out
}

fn highlight_css_line(line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("/*") || trimmed.starts_with('*') || trimmed.starts_with("//") {
        return vec![span(line, palette.muted, false)];
    }
    if let Some(colon) = line.find(':') {
        if !trimmed.starts_with('@') && !line.contains('{') {
            let mut out = vec![
                span(&line[..colon], palette.ansi[6], false),
                span(":", palette.muted, false),
            ];
            out.extend(highlight_value_expr(&line[colon + 1..], '\0', palette));
            return out;
        }
    }
    if line.contains('{') || trimmed.starts_with('@') || trimmed.starts_with('.') || trimmed.starts_with('#') {
        return vec![span(line, palette.accent, true)];
    }
    vec![span(line, palette.fg, false)]
}

fn highlight_value_expr(slice: &str, comment_char: char, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let chars: Vec<char> = slice.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < len {
        let ch = chars[i];
        if comment_char != '\0' && ch == comment_char {
            out.push(HighlightSpan {
                text: chars[i..].iter().collect(),
                color: palette.muted,
                bold: false,
            });
            break;
        }
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let start = i;
            i += 1;
            let mut esc = false;
            while i < len {
                if esc {
                    esc = false;
                } else if chars[i] == '\\' && quote == '"' {
                    esc = true;
                } else if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[2],
                bold: false,
            });
            continue;
        }
        if ch.is_ascii_digit() || (ch == '#' && i + 1 < len && chars[i + 1].is_ascii_hexdigit()) {
            let start = i;
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '_' | '%')) {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[3],
                bold: false,
            });
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '-')) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let is_bool = matches!(word.as_str(), "true" | "false" | "null" | "yes" | "no" | "none");
            out.push(HighlightSpan {
                text: word,
                color: if is_bool { palette.ansi[5] } else { palette.fg },
                bold: is_bool,
            });
            continue;
        }
        push_char_span(&mut out, ch, palette.fg, false);
        i += 1;
    }
    out
}

fn highlight_code_line(lang: SyntaxLang, line: &str, palette: &ThemePalette) -> Vec<HighlightSpan> {
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    // Rust attributes #[...] / #![...] or Python decorators @...
    let trimmed = line.trim_start();
    if lang == SyntaxLang::Rust && (trimmed.starts_with("#[") || trimmed.starts_with("#![")) {
        return vec![span(line, palette.ansi[3], false)];
    }
    if lang == SyntaxLang::C && trimmed.starts_with('#') {
        return vec![span(line, palette.ansi[5], true)];
    }

    while i < len {
        let ch = chars[i];

        // Line comments
        let is_line_comment = match lang {
            SyntaxLang::Rust | SyntaxLang::C | SyntaxLang::JavaScript => {
                ch == '/' && i + 1 < len && chars[i + 1] == '/'
            }
            SyntaxLang::Python | SyntaxLang::Bash => ch == '#',
            SyntaxLang::Sql => ch == '-' && i + 1 < len && chars[i + 1] == '-',
            _ => false,
        };
        if is_line_comment {
            out.push(HighlightSpan {
                text: chars[i..].iter().collect(),
                color: palette.muted,
                bold: false,
            });
            break;
        }

        // Inline block comment /* ... */
        if matches!(lang, SyntaxLang::Rust | SyntaxLang::C | SyntaxLang::JavaScript | SyntaxLang::Sql)
            && ch == '/'
            && i + 1 < len
            && chars[i + 1] == '*'
        {
            let start = i;
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.muted,
                bold: false,
            });
            continue;
        }

        // Strings ("...", '...', `...`)
        let is_quote = ch == '"'
            || (ch == '\'' && lang != SyntaxLang::Rust)
            || (ch == '`' && lang == SyntaxLang::JavaScript);
        if is_quote {
            let quote = ch;
            let start = i;
            i += 1;
            let mut esc = false;
            while i < len {
                if esc {
                    esc = false;
                } else if chars[i] == '\\' {
                    esc = true;
                } else if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[2],
                bold: false,
            });
            continue;
        }

        // Rust char literal 'a' / '\n' (distinct from lifetimes 'a)
        if lang == SyntaxLang::Rust && ch == '\'' {
            if i + 2 < len && chars[i + 1] != '\\' && chars[i + 2] == '\'' {
                out.push(HighlightSpan {
                    text: chars[i..i + 3].iter().collect(),
                    color: palette.ansi[2],
                    bold: false,
                });
                i += 3;
                continue;
            }
            if i + 3 < len && chars[i + 1] == '\\' && chars[i + 3] == '\'' {
                out.push(HighlightSpan {
                    text: chars[i..i + 4].iter().collect(),
                    color: palette.ansi[2],
                    bold: false,
                });
                i += 4;
                continue;
            }
            // Lifetime like 'static or 'a
            let start = i;
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[3],
                bold: false,
            });
            continue;
        }

        // Bash $VAR / ${VAR}
        if lang == SyntaxLang::Bash && ch == '$' {
            let start = i;
            i += 1;
            if i < len && chars[i] == '{' {
                while i < len && chars[i] != '}' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '?' | '#' | '@' | '*')) {
                    i += 1;
                }
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[6],
                bold: false,
            });
            continue;
        }

        // Python decorator @name
        if lang == SyntaxLang::Python && ch == '@' {
            let start = i;
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '.')) {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[3],
                bold: false,
            });
            continue;
        }

        // Numeric literals
        if ch.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '_'))
            {
                i += 1;
            }
            out.push(HighlightSpan {
                text: chars[start..i].iter().collect(),
                color: palette.ansi[3],
                bold: false,
            });
            continue;
        }

        // Identifiers / keywords / types / macros
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            // Rust macro invocation foo!
            let is_macro = lang == SyntaxLang::Rust && i < len && chars[i] == '!';
            if is_macro {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let (color, bold) = if is_macro {
                (palette.accent, false)
            } else if is_keyword(lang, &word) {
                (palette.ansi[5], true)
            } else if is_builtin_type_or_const(lang, &word) {
                (palette.ansi[6], false)
            } else if i < len && chars[i] == '(' {
                (palette.accent, false)
            } else {
                (palette.fg, false)
            };
            out.push(HighlightSpan {
                text: word,
                color,
                bold,
            });
            continue;
        }

        push_char_span(&mut out, ch, palette.fg, false);
        i += 1;
    }

    out
}

fn span(text: &str, color: [u8; 3], bold: bool) -> HighlightSpan {
    HighlightSpan {
        text: text.to_string(),
        color,
        bold,
    }
}

fn push_char_span(out: &mut Vec<HighlightSpan>, ch: char, color: [u8; 3], bold: bool) {
    if let Some(last) = out.last_mut() {
        if last.color == color && last.bold == bold {
            last.text.push(ch);
            return;
        }
    }
    out.push(HighlightSpan {
        text: ch.to_string(),
        color,
        bold,
    });
}

fn is_keyword(lang: SyntaxLang, word: &str) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        SyntaxLang::C => matches!(
            word,
            "auto"
                | "break"
                | "case"
                | "class"
                | "const"
                | "constexpr"
                | "continue"
                | "default"
                | "do"
                | "else"
                | "enum"
                | "extern"
                | "for"
                | "goto"
                | "if"
                | "inline"
                | "namespace"
                | "new"
                | "delete"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "typedef"
                | "typename"
                | "union"
                | "using"
                | "virtual"
                | "volatile"
                | "while"
        ),
        SyntaxLang::Python => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "case"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        SyntaxLang::JavaScript => matches!(
            word,
            "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "of"
                | "private"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "switch"
                | "this"
                | "throw"
                | "try"
                | "type"
                | "typeof"
                | "var"
                | "while"
                | "yield"
        ),
        SyntaxLang::Bash => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "until"
                | "case"
                | "esac"
                | "function"
                | "local"
                | "export"
                | "return"
                | "exit"
                | "shift"
                | "set"
                | "unset"
                | "readonly"
        ),
        SyntaxLang::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "SELECT"
                    | "FROM"
                    | "WHERE"
                    | "INSERT"
                    | "INTO"
                    | "VALUES"
                    | "UPDATE"
                    | "SET"
                    | "DELETE"
                    | "CREATE"
                    | "ALTER"
                    | "DROP"
                    | "TABLE"
                    | "INDEX"
                    | "VIEW"
                    | "JOIN"
                    | "INNER"
                    | "LEFT"
                    | "RIGHT"
                    | "OUTER"
                    | "ON"
                    | "AS"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "IN"
                    | "IS"
                    | "GROUP"
                    | "BY"
                    | "ORDER"
                    | "ASC"
                    | "DESC"
                    | "LIMIT"
                    | "OFFSET"
                    | "HAVING"
                    | "DISTINCT"
                    | "UNION"
                    | "WITH"
                    | "CASE"
                    | "WHEN"
                    | "THEN"
                    | "ELSE"
                    | "END"
                    | "PRIMARY"
                    | "KEY"
                    | "FOREIGN"
                    | "REFERENCES"
            )
        }
        _ => false,
    }
}

fn is_builtin_type_or_const(lang: SyntaxLang, word: &str) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "bool"
                | "char"
                | "str"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
                | "Box"
                | "Arc"
                | "HashMap"
                | "HashSet"
                | "Path"
                | "PathBuf"
                | "true"
                | "false"
        ),
        SyntaxLang::C => matches!(
            word,
            "void"
                | "bool"
                | "char"
                | "short"
                | "int"
                | "long"
                | "float"
                | "double"
                | "signed"
                | "unsigned"
                | "size_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int32_t"
                | "int64_t"
                | "NULL"
                | "nullptr"
                | "true"
                | "false"
        ),
        SyntaxLang::Python => matches!(
            word,
            "True" | "False" | "None" | "self" | "int" | "str" | "float" | "bool" | "list" | "dict" | "tuple" | "set"
        ),
        SyntaxLang::JavaScript => matches!(
            word,
            "true"
                | "false"
                | "null"
                | "undefined"
                | "NaN"
                | "string"
                | "number"
                | "boolean"
                | "void"
                | "any"
                | "unknown"
                | "Promise"
                | "Array"
                | "Record"
        ),
        SyntaxLang::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "NULL" | "TRUE" | "FALSE" | "INT" | "INTEGER" | "BIGINT" | "TEXT" | "VARCHAR" | "BOOLEAN" | "TIMESTAMP" | "FLOAT" | "NUMERIC"
            )
        }
        _ => false,
    }
}

#[cfg(test)]
mod syntax_tests {
    use super::*;
    use crate::config::ThemePreset;

    #[test]
    fn detects_languages_and_auto_detects_piped_diff() {
        assert_eq!(
            SyntaxLang::from_path_and_lines(Path::new("src/main.rs"), &[]),
            SyntaxLang::Rust
        );
        assert_eq!(
            SyntaxLang::from_path_and_lines(Path::new("query.sql"), &[]),
            SyntaxLang::Sql
        );
        let piped_diff = vec![
            "diff --git a/src/main.rs b/src/main.rs".to_string(),
            "--- a/src/main.rs".to_string(),
            "+++ b/src/main.rs".to_string(),
            "@@ -1,3 +1,4 @@".to_string(),
            "+let x = 42;".to_string(),
        ];
        assert_eq!(
            SyntaxLang::from_path_and_lines(Path::new("/tmp/svela-pipe-abc.txt"), &piped_diff),
            SyntaxLang::Diff
        );
        assert_eq!(
            diff_line_kind(SyntaxLang::Diff, "@@ -1,3 +1,4 @@"),
            DiffLineKind::Hunk
        );
        assert_eq!(
            diff_line_kind(SyntaxLang::Diff, "+added"),
            DiffLineKind::Added
        );
        assert_eq!(
            diff_line_kind(SyntaxLang::Diff, "-removed"),
            DiffLineKind::Removed
        );
    }

    #[test]
    fn highlights_rust_keywords_strings_and_comments() {
        let palette = ThemePreset::TokyoNight.palette();
        let spans = highlight_line(SyntaxLang::Rust, r#"pub fn hi() -> &str { "ok" } // note"#, &palette);
        assert!(spans.iter().any(|s| s.text == "pub" && s.bold && s.color == palette.ansi[5]));
        assert!(spans.iter().any(|s| s.text == "\"ok\"" && s.color == palette.ansi[2]));
        assert!(spans.iter().any(|s| s.text == "// note" && s.color == palette.muted));
    }
}
