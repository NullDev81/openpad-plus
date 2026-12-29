use std::ops::Range;
use tree_sitter::{Language, Node, Parser};

pub type SyntaxLanguage = SyntaxLang;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxLang {
    Plain,
    Rust,
    Json,
    Python,
    JavaScript,
    C,
    Html,
    Css,
    Yaml,
    Bash,
    Markdown,
    Toml,
    Xml,
    Sql,
    PowerShell,
}

impl SyntaxLang {
    pub fn from_extension(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            "rs" => SyntaxLang::Rust,
            "json" | "jsonc" => SyntaxLang::Json,
            "py" | "pyi" => SyntaxLang::Python,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => SyntaxLang::JavaScript,
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" => SyntaxLang::C,
            "html" | "htm" | "xhtml" => SyntaxLang::Html,
            "css" | "scss" | "less" => SyntaxLang::Css,
            "yaml" | "yml" => SyntaxLang::Yaml,
            "sh" | "bash" | "zsh" => SyntaxLang::Bash,
            "md" | "markdown" => SyntaxLang::Markdown,
            "toml" => SyntaxLang::Toml,
            "xml" | "svg" | "csproj" => SyntaxLang::Xml,
            "sql" => SyntaxLang::Sql,
            "ps1" | "psm1" | "psd1" => SyntaxLang::PowerShell,
            _ => SyntaxLang::Plain,
        }
    }

    pub fn from_filename(name: &str) -> Self {
        match name.rsplit_once('.') {
            Some((_, ext)) => Self::from_extension(ext),
            None => SyntaxLang::Plain,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SyntaxLang::Plain => "Plain",
            SyntaxLang::Rust => "Rust",
            SyntaxLang::Json => "JSON",
            SyntaxLang::Python => "Python",
            SyntaxLang::JavaScript => "JS/TS",
            SyntaxLang::C => "C/C++",
            SyntaxLang::Html => "HTML",
            SyntaxLang::Css => "CSS",
            SyntaxLang::Yaml => "YAML",
            SyntaxLang::Bash => "Bash",
            SyntaxLang::Markdown => "Markdown",
            SyntaxLang::Toml => "TOML",
            SyntaxLang::Xml => "XML",
            SyntaxLang::Sql => "SQL",
            SyntaxLang::PowerShell => "PowerShell",
        }
    }

    /// Returns `(prefix, suffix)` for language-aware line comment toggling (`Ctrl+/`).
    pub fn comment_prefix(self) -> (&'static str, &'static str) {
        match self {
            SyntaxLang::Html | SyntaxLang::Xml => ("<!-- ", " -->"),
            SyntaxLang::Python
            | SyntaxLang::Yaml
            | SyntaxLang::Bash
            | SyntaxLang::Toml
            | SyntaxLang::PowerShell => ("# ", ""),
            SyntaxLang::Sql => ("-- ", ""),
            SyntaxLang::Css => ("/* ", " */"),
            _ => ("// ", ""),
        }
    }

    fn ts_language(self) -> Option<Language> {
        match self {
            SyntaxLang::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            SyntaxLang::Json => Some(tree_sitter_json::LANGUAGE.into()),
            SyntaxLang::Python => Some(tree_sitter_python::LANGUAGE.into()),
            SyntaxLang::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            SyntaxLang::C => Some(tree_sitter_c::LANGUAGE.into()),
            SyntaxLang::Html => Some(tree_sitter_html::LANGUAGE.into()),
            SyntaxLang::Css => Some(tree_sitter_css::LANGUAGE.into()),
            SyntaxLang::Yaml => Some(tree_sitter_yaml::LANGUAGE.into()),
            SyntaxLang::Bash => Some(tree_sitter_bash::LANGUAGE.into()),
            SyntaxLang::Plain
            | SyntaxLang::Markdown
            | SyntaxLang::Toml
            | SyntaxLang::Xml
            | SyntaxLang::Sql
            | SyntaxLang::PowerShell => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Tag,
    Attribute,
    Keyword,
    String,
    Number,
    Comment,
    Function,
    Type,
    Operator,
    Plain,
}

/// Reusable highlighter that retains a single `tree_sitter::Parser` instance and caches
/// spans keyed by `(doc_version, lang)` so unchanged renders return in O(1).
pub struct SyntaxHighlighter {
    parser: Parser,
    current_lang: Option<SyntaxLang>,
    last_key: Option<(u64, SyntaxLang)>,
    cached_spans: Vec<(Range<usize>, TokenKind)>,
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        Self::new()
    }
}

/// Hard cap on syntax highlighting input size (512 KB) to prevent UI thread freezes.
pub const MAX_HIGHLIGHT_BYTES: usize = 512 * 1024;

impl SyntaxHighlighter {
    pub fn new() -> Self {
        Self {
            parser: Parser::new(),
            current_lang: None,
            last_key: None,
            cached_spans: Vec::new(),
        }
    }

    pub fn highlight_cached(
        &mut self,
        doc_version: u64,
        lang: SyntaxLanguage,
        text: &str,
    ) -> &[(Range<usize>, TokenKind)] {
        if self.last_key == Some((doc_version, lang)) {
            return &self.cached_spans;
        }

        self.cached_spans.clear();
        if !text.is_empty() {
            if text.len() > MAX_HIGHLIGHT_BYTES {
                self.cached_spans.push((0..text.len(), TokenKind::Plain));
                self.last_key = Some((doc_version, lang));
                return &self.cached_spans;
            }
            if let Some(ts_lang) = lang.ts_language() {
                if self.current_lang != Some(lang) {
                    if self.parser.set_language(&ts_lang).is_ok() {
                        self.current_lang = Some(lang);
                    } else {
                        self.cached_spans.push((0..text.len(), TokenKind::Plain));
                        self.last_key = Some((doc_version, lang));
                        return &self.cached_spans;
                    }
                }
                if let Some(tree) = self.parser.parse(text, None) {
                    flatten_tree(tree.root_node(), lang, text, &mut self.cached_spans);
                } else {
                    self.cached_spans.push((0..text.len(), TokenKind::Plain));
                }
            } else {
                match lang {
                    SyntaxLang::Markdown
                    | SyntaxLang::Toml
                    | SyntaxLang::Xml
                    | SyntaxLang::Sql
                    | SyntaxLang::PowerShell => {
                        highlight_rule_based(text, lang, &mut self.cached_spans);
                    }
                    _ => {
                        self.cached_spans.push((0..text.len(), TokenKind::Plain));
                    }
                }
            }
        }

        self.last_key = Some((doc_version, lang));
        &self.cached_spans
    }
}

fn flatten_tree(
    root: Node<'_>,
    lang: SyntaxLang,
    text: &str,
    out: &mut Vec<(Range<usize>, TokenKind)>,
) {
    let mut raw = Vec::new();
    collect_tokens(root, lang, &mut raw);
    finalize_spans(raw, text, out);
}

fn finalize_spans(
    mut raw: Vec<(Range<usize>, TokenKind)>,
    text: &str,
    out: &mut Vec<(Range<usize>, TokenKind)>,
) {
    let text_len = text.len();
    raw.sort_by_key(|(r, _)| (r.start, r.end));
    let mut cursor = 0usize;
    for (range, kind) in raw {
        if range.start >= range.end
            || range.end > text_len
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            continue;
        }
        if range.start < cursor {
            continue;
        }
        if range.start > cursor {
            out.push((cursor..range.start, TokenKind::Plain));
        }
        out.push((range.clone(), kind));
        cursor = range.end;
    }
    if cursor < text_len {
        out.push((cursor..text_len, TokenKind::Plain));
    }
}

/// Highlights `source` using tree-sitter 0.24 or rule-based fallback and returns
/// non-overlapping byte ranges paired with their `TokenKind`.
pub fn highlight(source: &str, lang: SyntaxLang) -> Vec<(Range<usize>, TokenKind)> {
    let mut highlighter = SyntaxHighlighter::new();
    highlighter.highlight_cached(0, lang, source).to_vec()
}

fn collect_tokens(node: Node<'_>, lang: SyntaxLang, out: &mut Vec<(Range<usize>, TokenKind)>) {
    let kind_str = node.kind();

    if is_comment_kind(kind_str) {
        out.push((node.byte_range(), TokenKind::Comment));
        return;
    }

    if lang == SyntaxLang::Html {
        match kind_str {
            "tag_name" | "doctype" => {
                out.push((node.byte_range(), TokenKind::Tag));
                return;
            }
            "attribute_name" => {
                out.push((node.byte_range(), TokenKind::Attribute));
                return;
            }
            "quoted_attribute_value" | "attribute_value" => {
                out.push((node.byte_range(), TokenKind::String));
                return;
            }
            "<" | ">" | "</" | "/>" | "=" => {
                out.push((node.byte_range(), TokenKind::Operator));
                return;
            }
            _ => {}
        }
    }

    if lang == SyntaxLang::Css {
        match kind_str {
            "tag_name" | "class_name" | "id_name" | "pseudo_class_selector" => {
                out.push((node.byte_range(), TokenKind::Tag));
                return;
            }
            "property_name" => {
                out.push((node.byte_range(), TokenKind::Attribute));
                return;
            }
            "string_value" | "color_value" => {
                out.push((node.byte_range(), TokenKind::String));
                return;
            }
            "integer_value" | "float_value" => {
                out.push((node.byte_range(), TokenKind::Number));
                return;
            }
            _ => {}
        }
    }

    if lang == SyntaxLang::Yaml {
        if node.parent().is_some_and(|p| {
            p.kind() == "block_mapping_pair"
                && p.child_by_field_name("key").map(|k| k.id()) == Some(node.id())
        }) {
            out.push((node.byte_range(), TokenKind::Attribute));
            return;
        }
        if matches!(kind_str, "single_quote_scalar" | "double_quote_scalar") {
            out.push((node.byte_range(), TokenKind::String));
            return;
        }
        if matches!(
            kind_str,
            "integer_scalar" | "float_scalar" | "boolean_scalar" | "null_scalar"
        ) {
            out.push((node.byte_range(), TokenKind::Number));
            return;
        }
    }

    if lang == SyntaxLang::Bash {
        match kind_str {
            "command_name" => {
                out.push((node.byte_range(), TokenKind::Function));
                return;
            }
            "variable_name" | "simple_expansion" | "expansion" => {
                out.push((node.byte_range(), TokenKind::Attribute));
                return;
            }
            "raw_string" | "string" => {
                out.push((node.byte_range(), TokenKind::String));
                return;
            }
            _ => {}
        }
    }

    if is_string_kind(kind_str) {
        if lang == SyntaxLang::Json
            && node.parent().is_some_and(|p| {
                p.kind() == "pair"
                    && p.child_by_field_name("key").map(|k| k.id()) == Some(node.id())
            })
        {
            out.push((node.byte_range(), TokenKind::Function));
        } else {
            out.push((node.byte_range(), TokenKind::String));
        }
        return;
    }

    if node.child_count() == 0 {
        let tok = classify_leaf(&node, kind_str, lang);
        if tok != TokenKind::Plain {
            out.push((node.byte_range(), tok));
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_tokens(child, lang, out);
    }
}

fn is_comment_kind(kind: &str) -> bool {
    kind.contains("comment")
}

fn is_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "string"
            | "template_string"
            | "byte_string_literal"
    )
}

fn classify_leaf(node: &Node<'_>, kind: &str, lang: SyntaxLang) -> TokenKind {
    if kind.contains("integer")
        || kind.contains("float")
        || kind == "number"
        || kind == "number_literal"
        || kind == "true"
        || kind == "false"
        || kind == "null"
        || kind == "True"
        || kind == "False"
        || kind == "None"
    {
        return TokenKind::Number;
    }

    if kind == "type_identifier"
        || kind == "primitive_type"
        || kind == "predefined_type"
        || kind == "builtin_type"
    {
        return TokenKind::Type;
    }

    if kind == "identifier" || kind == "field_identifier" || kind == "property_identifier" {
        if let Some(parent) = node.parent() {
            let pk = parent.kind();
            if (pk == "function_item"
                || pk == "function_definition"
                || pk == "function_declaration"
                || pk == "method_definition"
                || pk == "function_declarator")
                && (parent.child_by_field_name("name").map(|n| n.id()) == Some(node.id())
                    || parent.child_by_field_name("declarator").map(|n| n.id()) == Some(node.id()))
            {
                return TokenKind::Function;
            }
            if (pk == "call_expression" || pk == "call")
                && parent.child_by_field_name("function").map(|n| n.id()) == Some(node.id())
            {
                return TokenKind::Function;
            }
            if pk == "macro_invocation" {
                return TokenKind::Function;
            }
        }
        return TokenKind::Plain;
    }

    if is_keyword(kind, lang) {
        return TokenKind::Keyword;
    }
    if is_operator(kind) {
        return TokenKind::Operator;
    }
    TokenKind::Plain
}

fn is_keyword(kind: &str, lang: SyntaxLang) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            kind,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "if"
                | "else"
                | "match"
                | "for"
                | "while"
                | "loop"
                | "return"
                | "break"
                | "continue"
                | "where"
                | "const"
                | "static"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "as"
                | "in"
                | "type"
                | "unsafe"
                | "self"
                | "Self"
                | "super"
                | "crate"
        ),
        SyntaxLang::Python => matches!(
            kind,
            "def"
                | "class"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "while"
                | "import"
                | "from"
                | "as"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "break"
                | "continue"
                | "lambda"
                | "yield"
                | "async"
                | "await"
                | "and"
                | "or"
                | "not"
                | "in"
                | "is"
        ),
        SyntaxLang::JavaScript => matches!(
            kind,
            "function"
                | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "class"
                | "extends"
                | "import"
                | "export"
                | "from"
                | "default"
                | "async"
                | "await"
                | "new"
                | "this"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "typeof"
                | "instanceof"
        ),
        SyntaxLang::C => matches!(
            kind,
            "if" | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "return"
                | "struct"
                | "enum"
                | "union"
                | "typedef"
                | "const"
                | "static"
                | "extern"
                | "sizeof"
                | "void"
                | "auto"
                | "volatile"
                | "inline"
        ),
        SyntaxLang::Bash => matches!(
            kind,
            "if" | "then"
                | "elif"
                | "else"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "function"
                | "export"
                | "local"
                | "return"
        ),
        SyntaxLang::Css => matches!(kind, "@media" | "@import" | "@keyframes" | "!important"),
        _ => false,
    }
}

fn is_operator(kind: &str) -> bool {
    matches!(
        kind,
        "+" | "-"
            | "*"
            | "/"
            | "%"
            | "="
            | "=="
            | "!="
            | "<"
            | ">"
            | "<="
            | ">="
            | "&&"
            | "||"
            | "!"
            | "&"
            | "|"
            | "^"
            | "->"
            | "=>"
            | "::"
            | "+="
            | "-="
            | "*="
            | "/="
            | ".."
            | "..="
            | "?"
    )
}

/// Lightweight rule-based fallback highlighter for Markdown, TOML, XML, SQL, and PowerShell.
fn highlight_rule_based(text: &str, lang: SyntaxLang, out: &mut Vec<(Range<usize>, TokenKind)>) {
    let mut raw = Vec::new();
    let mut offset = 0usize;

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line_len = line.len();
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();

        match lang {
            SyntaxLang::Markdown => {
                if trimmed.starts_with('#') {
                    raw.push((offset + lead..offset + line_len, TokenKind::Tag));
                } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
                    raw.push((offset + lead..offset + lead + 1, TokenKind::Operator));
                }
                scan_delimiters(line, offset, '`', TokenKind::String, &mut raw);
            }
            SyntaxLang::Toml => {
                if trimmed.starts_with('#') {
                    raw.push((offset + lead..offset + line_len, TokenKind::Comment));
                } else if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    raw.push((offset + lead..offset + line_len, TokenKind::Tag));
                } else if let Some(eq) = line.find('=') {
                    raw.push((offset..offset + eq, TokenKind::Attribute));
                    scan_quotes_and_numbers(&line[eq + 1..], offset + eq + 1, &mut raw);
                }
            }
            SyntaxLang::Xml => {
                scan_xml_line(line, offset, &mut raw);
            }
            SyntaxLang::Sql => {
                if trimmed.starts_with("--") {
                    raw.push((offset + lead..offset + line_len, TokenKind::Comment));
                } else {
                    scan_words_and_quotes(
                        line,
                        offset,
                        &[
                            "select", "from", "where", "insert", "into", "values", "update", "set",
                            "delete", "create", "table", "drop", "join", "on", "as", "and", "or",
                            "not", "order", "by", "group", "limit", "null", "primary", "key",
                        ],
                        &mut raw,
                    );
                }
            }
            SyntaxLang::PowerShell => {
                if trimmed.starts_with('#') {
                    raw.push((offset + lead..offset + line_len, TokenKind::Comment));
                } else {
                    scan_ps_line(line, offset, &mut raw);
                }
            }
            _ => {}
        }

        offset = offset.saturating_add(raw_line.len()).saturating_add(1);
    }

    finalize_spans(raw, text, out);
}

fn scan_delimiters(
    line: &str,
    base: usize,
    delim: char,
    kind: TokenKind,
    out: &mut Vec<(Range<usize>, TokenKind)>,
) {
    let mut start: Option<usize> = None;
    for (i, ch) in line.char_indices() {
        if ch == delim {
            if let Some(s) = start.take() {
                out.push((base + s..base + i + ch.len_utf8(), kind));
            } else {
                start = Some(i);
            }
        }
    }
}

fn scan_quotes_and_numbers(slice: &str, base: usize, out: &mut Vec<(Range<usize>, TokenKind)>) {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let s = i;
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push((base + s..base + i, TokenKind::String));
        } else if bytes[i].is_ascii_digit() {
            let s = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            out.push((base + s..base + i, TokenKind::Number));
        } else if bytes[i] == b'#' {
            out.push((base + i..base + bytes.len(), TokenKind::Comment));
            break;
        } else {
            i += 1;
        }
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn scan_xml_line(line: &str, base: usize, out: &mut Vec<(Range<usize>, TokenKind)>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            let end = find_bytes(&bytes[i..], b"-->").map_or(bytes.len(), |p| i + p + 3);
            out.push((base + i..base + end, TokenKind::Comment));
            i = end;
        } else if bytes[i] == b'<' {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(bytes.len(), |p| i + p + 1);
            out.push((base + i..base + end, TokenKind::Tag));
            i = end;
        } else {
            i += 1;
        }
    }
}

fn scan_words_and_quotes(
    line: &str,
    base: usize,
    keywords: &[&str],
    out: &mut Vec<(Range<usize>, TokenKind)>,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let q = bytes[i];
            let s = i;
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push((base + s..base + i, TokenKind::String));
        } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let s = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = line[s..i].to_ascii_lowercase();
            if keywords.contains(&word.as_str()) {
                out.push((base + s..base + i, TokenKind::Keyword));
            }
        } else if bytes[i].is_ascii_digit() {
            let s = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            out.push((base + s..base + i, TokenKind::Number));
        } else {
            i += 1;
        }
    }
}

fn scan_ps_line(line: &str, base: usize, out: &mut Vec<(Range<usize>, TokenKind)>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let s = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push((base + s..base + i, TokenKind::Attribute));
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let s = i;
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push((base + s..base + i, TokenKind::String));
        } else if bytes[i].is_ascii_alphabetic() {
            let s = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
            let w = line[s..i].to_ascii_lowercase();
            if matches!(
                w.as_str(),
                "if" | "else" | "foreach" | "for" | "while" | "function" | "return" | "param"
            ) {
                out.push((base + s..base + i, TokenKind::Keyword));
            } else if w.contains('-') {
                out.push((base + s..base + i, TokenKind::Function));
            }
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_tokens() {
        let src = "fn main() { let x: i32 = 42; // hi\n let s = \"ok\"; }";
        let spans = highlight(src, SyntaxLang::Rust);
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::Keyword && &src[r.clone()] == "fn")
        );
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::Function && &src[r.clone()] == "main")
        );
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::Type && &src[r.clone()] == "i32")
        );
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::Number && &src[r.clone()] == "42")
        );
        assert!(spans.iter().any(|(_, k)| *k == TokenKind::Comment));
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::String && &src[r.clone()] == "\"ok\"")
        );
    }

    #[test]
    fn highlights_json_keys_and_values() {
        let src = r#"{"name": "OpenPad", "version": 1}"#;
        let spans = highlight(src, SyntaxLang::Json);
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::Function && &src[r.clone()] == "\"name\"")
        );
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::String && &src[r.clone()] == "\"OpenPad\"")
        );
        assert!(
            spans
                .iter()
                .any(|(r, k)| *k == TokenKind::Number && &src[r.clone()] == "1")
        );
    }

    #[test]
    fn highlights_python_js_c() {
        let py = highlight("def greet():\n    return 1\n", SyntaxLang::Python);
        assert!(py.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(py.iter().any(|(_, k)| *k == TokenKind::Function));

        let js = highlight("const f = () => 'hi';", SyntaxLang::JavaScript);
        assert!(js.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(js.iter().any(|(_, k)| *k == TokenKind::String));

        let c = highlight("int main() { return 0; }", SyntaxLang::C);
        assert!(c.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(c.iter().any(|(_, k)| *k == TokenKind::Number));
    }

    #[test]
    fn highlights_html_css_yaml_bash() {
        let html = r#"<div class="hero"><!-- note -->hi</div>"#;
        let hs = highlight(html, SyntaxLang::Html);
        assert!(
            hs.iter()
                .any(|(r, k)| *k == TokenKind::Tag && &html[r.clone()] == "div")
        );
        assert!(
            hs.iter()
                .any(|(r, k)| *k == TokenKind::Attribute && &html[r.clone()] == "class")
        );
        assert!(hs.iter().any(|(_, k)| *k == TokenKind::String));
        assert!(hs.iter().any(|(_, k)| *k == TokenKind::Comment));

        let css = "body { color: #fff; font-size: 14px; }";
        let cs = highlight(css, SyntaxLang::Css);
        assert!(cs.iter().any(|(_, k)| *k == TokenKind::Tag));
        assert!(
            cs.iter()
                .any(|(r, k)| *k == TokenKind::Attribute && &css[r.clone()] == "color")
        );

        let yaml = "name: \"openpad\"\n# comment\n";
        let ys = highlight(yaml, SyntaxLang::Yaml);
        assert!(ys.iter().any(|(_, k)| *k == TokenKind::Attribute));
        assert!(ys.iter().any(|(_, k)| *k == TokenKind::String));
        assert!(ys.iter().any(|(_, k)| *k == TokenKind::Comment));

        let bash = "echo \"hello\" # greet";
        let bs = highlight(bash, SyntaxLang::Bash);
        assert!(
            bs.iter()
                .any(|(r, k)| *k == TokenKind::Function && &bash[r.clone()] == "echo")
        );
        assert!(bs.iter().any(|(_, k)| *k == TokenKind::String));
        assert!(bs.iter().any(|(_, k)| *k == TokenKind::Comment));
    }

    #[test]
    fn highlights_rule_based_fallbacks() {
        let md = highlight("# Title\n`code`", SyntaxLang::Markdown);
        assert!(md.iter().any(|(_, k)| *k == TokenKind::Tag));
        assert!(md.iter().any(|(_, k)| *k == TokenKind::String));

        let toml = highlight("[package]\nname = \"openpad\"\n", SyntaxLang::Toml);
        assert!(toml.iter().any(|(_, k)| *k == TokenKind::Tag));
        assert!(toml.iter().any(|(_, k)| *k == TokenKind::Attribute));
        assert!(toml.iter().any(|(_, k)| *k == TokenKind::String));

        let xml = highlight("<root><!-- c --></root>", SyntaxLang::Xml);
        assert!(xml.iter().any(|(_, k)| *k == TokenKind::Tag));
        assert!(xml.iter().any(|(_, k)| *k == TokenKind::Comment));

        let sql = highlight("SELECT * FROM users WHERE id = 1", SyntaxLang::Sql);
        assert!(sql.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(sql.iter().any(|(_, k)| *k == TokenKind::Number));

        let ps = highlight("$x = Get-Item \"foo\"", SyntaxLang::PowerShell);
        assert!(ps.iter().any(|(_, k)| *k == TokenKind::Attribute));
        assert!(ps.iter().any(|(_, k)| *k == TokenKind::Function));
        assert!(ps.iter().any(|(_, k)| *k == TokenKind::String));
    }

    #[test]
    fn cached_highlighter_reuses_spans_for_same_version() {
        let mut h = SyntaxHighlighter::new();
        let src = "fn demo() -> i32 { 1 }";
        let first = h.highlight_cached(1, SyntaxLang::Rust, src).to_vec();
        let cached = h.highlight_cached(1, SyntaxLang::Rust, "").to_vec();
        assert_eq!(first, cached);

        let updated = h.highlight_cached(2, SyntaxLang::Plain, "hello").to_vec();
        assert_eq!(updated, vec![(0..5, TokenKind::Plain)]);
    }

    #[test]
    fn xml_highlighter_handles_multibyte_utf8() {
        let xml = "café 🦀 <note attr=\"naïve\">中文<!-- résumé --></note>";
        let spans = highlight(xml, SyntaxLang::Xml);
        assert!(spans.iter().any(|(_, k)| *k == TokenKind::Tag));
        assert!(spans.iter().any(|(_, k)| *k == TokenKind::Comment));
        for (r, _) in spans {
            assert!(xml.is_char_boundary(r.start) && xml.is_char_boundary(r.end));
        }
    }
}
