//! A small, allocation-light line highlighter for fenced code blocks. It knows
//! comments, strings, numbers, keywords and capitalized type names for the
//! languages agents print most; anything else falls back to plain code color.
use crate::theme;
use ratatui::{style::Modifier, text::Span};

#[derive(Clone, Copy)]
enum Family {
    /// `//` comments: Rust, JS/TS, Go, C-likes, Java, Kotlin, Swift.
    Slash,
    /// `#` comments: Python, shell, Ruby, YAML, TOML.
    Hash,
    /// `--` comments: SQL, Lua, Haskell.
    Dash,
    /// Strings and literals only.
    Data,
    Plain,
}

fn family(lang: &str) -> Family {
    match lang.to_ascii_lowercase().as_str() {
        "rust" | "rs" | "js" | "javascript" | "jsx" | "ts" | "typescript" | "tsx" | "go" | "c"
        | "h" | "cpp" | "c++" | "cc" | "java" | "kotlin" | "kt" | "swift" | "cs" | "csharp"
        | "scala" | "dart" | "zig" | "php" => Family::Slash,
        "python" | "py" | "sh" | "bash" | "zsh" | "shell" | "console" | "ruby" | "rb" | "yaml"
        | "yml" | "toml" | "ini" | "dockerfile" | "make" | "makefile" | "r" | "perl" | "nix"
        | "fish" | "ps1" | "powershell" => Family::Hash,
        "sql" | "lua" | "haskell" | "hs" | "elm" => Family::Dash,
        "json" | "jsonc" | "json5" => Family::Data,
        _ => Family::Plain,
    }
}

const KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "crate",
    "def",
    "default",
    "defer",
    "del",
    "do",
    "done",
    "elif",
    "else",
    "enum",
    "esac",
    "except",
    "export",
    "extends",
    "false",
    "fi",
    "finally",
    "fn",
    "for",
    "from",
    "func",
    "function",
    "go",
    "if",
    "impl",
    "import",
    "in",
    "interface",
    "is",
    "lambda",
    "let",
    "loop",
    "match",
    "mod",
    "module",
    "move",
    "mut",
    "new",
    "nil",
    "None",
    "not",
    "null",
    "or",
    "and",
    "package",
    "pass",
    "pub",
    "raise",
    "ref",
    "return",
    "select",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "switch",
    "then",
    "this",
    "throw",
    "trait",
    "true",
    "True",
    "False",
    "try",
    "type",
    "typeof",
    "undefined",
    "unsafe",
    "use",
    "var",
    "void",
    "where",
    "while",
    "with",
    "yield",
    "local",
    "echo",
    "export",
    "readonly",
    "SELECT",
    "FROM",
    "WHERE",
    "INSERT",
    "UPDATE",
    "DELETE",
    "INTO",
    "VALUES",
    "JOIN",
    "ON",
    "AND",
    "OR",
    "NOT",
    "CREATE",
    "TABLE",
    "ORDER",
    "BY",
    "GROUP",
    "LIMIT",
];

/// Highlights one line of code in `lang`.
pub fn highlight(line: &str, lang: &str) -> Vec<Span<'static>> {
    let t = theme::get();
    let family = family(lang);
    let base = t.fg(t.text);
    if matches!(family, Family::Plain) {
        return vec![Span::styled(line.to_owned(), base)];
    }
    let comment = match family {
        Family::Slash => Some("//"),
        Family::Hash => Some("#"),
        Family::Dash => Some("--"),
        Family::Data | Family::Plain => None,
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut push = |text: &str, style| {
        if !text.is_empty() {
            spans.push(Span::styled(text.to_owned(), style));
        }
    };
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut index = 0;
    let mut plain_start = 0;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        let rest = &line[offset..];
        if let Some(marker) = comment
            && rest.starts_with(marker)
            // `#` inside words (Rust attributes aside) or `#!` shebangs still count.
            && (marker != "#" || offset == 0 || line[..offset].ends_with(char::is_whitespace))
        {
            push(&line[plain_start..offset], base);
            push(rest, t.muted().add_modifier(Modifier::ITALIC));
            return spans;
        }
        if matches!(ch, '"' | '\'' | '`') {
            // Rust lifetimes and char-free apostrophes are not strings.
            let lifetime = ch == '\''
                && matches!(family, Family::Slash)
                && chars.get(index + 2).is_none_or(|(_, after)| *after != '\'')
                && chars
                    .get(index + 1)
                    .is_some_and(|(_, next)| next.is_alphabetic());
            if !lifetime {
                let mut end = index + 1;
                while end < chars.len() && chars[end].1 != ch {
                    if chars[end].1 == '\\' {
                        end += 1;
                    }
                    end += 1;
                }
                let stop = chars.get(end + 1).map_or(line.len(), |(at, _)| *at);
                push(&line[plain_start..offset], base);
                push(&line[offset..stop], t.fg(t.good));
                index = end + 1;
                plain_start = stop;
                continue;
            }
        }
        if ch.is_alphanumeric() || ch == '_' {
            let start = index;
            while index < chars.len() && (chars[index].1.is_alphanumeric() || chars[index].1 == '_')
            {
                index += 1;
            }
            let stop = chars.get(index).map_or(line.len(), |(at, _)| *at);
            let word = &line[offset..stop];
            let style = if word.starts_with(|c: char| c.is_ascii_digit()) {
                Some(t.fg(t.warn))
            } else if (!matches!(family, Family::Data) && KEYWORDS.contains(&word))
                || (matches!(family, Family::Data) && matches!(word, "true" | "false" | "null"))
            {
                Some(t.fg(t.tool))
            } else if !matches!(family, Family::Data)
                && word.starts_with(|c: char| c.is_ascii_uppercase())
                && word.chars().any(|c| c.is_lowercase())
            {
                Some(t.fg(t.accent))
            } else {
                None
            };
            if let Some(style) = style {
                push(&line[plain_start..offset], base);
                push(word, style);
                plain_start = stop;
            }
            let _ = start;
            continue;
        }
        index += 1;
    }
    push(&line[plain_start..], base);
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(line: &str, lang: &str) -> Vec<String> {
        highlight(line, lang)
            .iter()
            .map(|span| span.content.to_string())
            .collect()
    }

    #[test]
    fn splits_keywords_strings_numbers_and_comments() {
        assert_eq!(
            pieces("let x = \"a // b\"; // note", "rust"),
            ["let", " x = ", "\"a // b\"", "; ", "// note"]
        );
        assert_eq!(
            pieces("fn f<'a>(s: &'a str) -> u8 { 42 }", "rs").concat(),
            "fn f<'a>(s: &'a str) -> u8 { 42 }"
        );
        assert_eq!(
            pieces("x = 'it\\'s' # done", "python"),
            ["x = ", "'it\\'s'", " ", "# done"]
        );
        assert_eq!(pieces("echo \"$HOME\" # path", "sh")[0], "echo");
        assert_eq!(
            pieces("{\"a\": true}", "json"),
            ["{", "\"a\"", ": ", "true", "}"]
        );
        assert_eq!(pieces("anything goes", "text"), ["anything goes"]);
        assert_eq!(pieces("Vec::new()", "rust")[0], "Vec");
        let rebuilt: String = pieces("unterminated \"string", "js").concat();
        assert_eq!(rebuilt, "unterminated \"string");
    }
}
