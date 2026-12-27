use crate::document::Document;
use fancy_regex::{Regex, RegexBuilder};
use std::fmt;
use std::io;

pub const MAX_REGEX_BACKTRACK_LIMIT: usize = 200_000;
pub const MAX_REGEX_SIZE_BYTES: usize = 1024 * 1024;
pub const MAX_SEARCH_MATCHES: usize = 50_000;
pub const MAX_REPLACE_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum SearchError {
    Regex(Box<fancy_regex::Error>),
    Io(io::Error),
    LimitExceeded(String),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SearchError::Regex(e) => write!(f, "regex error: {e}"),
            SearchError::Io(e) => write!(f, "io error: {e}"),
            SearchError::LimitExceeded(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<fancy_regex::Error> for SearchError {
    fn from(e: fancy_regex::Error) -> Self {
        SearchError::Regex(Box::new(e))
    }
}

impl From<Box<fancy_regex::Error>> for SearchError {
    fn from(e: Box<fancy_regex::Error>) -> Self {
        SearchError::Regex(e)
    }
}

impl From<io::Error> for SearchError {
    fn from(e: io::Error) -> Self {
        SearchError::Io(e)
    }
}

/// Compiles a `fancy_regex::Regex` with explicit backtrack and size limits to mitigate ReDoS.
pub fn build_safe_regex(pattern: &str) -> Result<Regex, Box<fancy_regex::Error>> {
    RegexBuilder::new(pattern)
        .backtrack_limit(MAX_REGEX_BACKTRACK_LIMIT)
        .delegate_size_limit(MAX_REGEX_SIZE_BYTES)
        .delegate_dfa_size_limit(MAX_REGEX_SIZE_BYTES)
        .build()
        .map_err(Box::new)
}

/// Finds all regex match spans as `(byte_start, byte_end)` over `doc`.
pub fn find_all(
    doc: &Document,
    pattern: &str,
) -> Result<Vec<(usize, usize)>, Box<fancy_regex::Error>> {
    find_all_str(&doc.as_string(), pattern)
}

/// Finds regex match spans as `(byte_start, byte_end)` over a string slice, capped at
/// `MAX_SEARCH_MATCHES` with ReDoS backtracking limits enabled.
pub fn find_all_str(
    text: &str,
    pattern: &str,
) -> Result<Vec<(usize, usize)>, Box<fancy_regex::Error>> {
    let re = build_safe_regex(pattern)?;
    let mut out = Vec::new();
    for mat in re.find_iter(text) {
        let m = mat.map_err(Box::new)?;
        out.push((m.start(), m.end()));
        if out.len() >= MAX_SEARCH_MATCHES {
            break;
        }
    }
    Ok(out)
}

/// Replaces all regex matches in `doc` and returns the number of replacements performed.
///
/// Replacements are materialized in memory (with ReDoS and output-size limits) and committed
/// through `Document::replace_all_atomic` so the entire Replace All operation is ONE undo step.
pub fn replace_all(
    doc: &mut Document,
    pattern: &str,
    replacement: &str,
) -> Result<usize, SearchError> {
    let re = build_safe_regex(pattern)?;
    let haystack = doc.as_string();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut projected_len = haystack.len();

    for caps_res in re.captures_iter(&haystack) {
        let caps = caps_res?;
        let Some(m) = caps.get(0) else {
            continue;
        };
        if edits.len() >= MAX_SEARCH_MATCHES {
            return Err(SearchError::LimitExceeded(format!(
                "match count exceeded limit ({MAX_SEARCH_MATCHES})"
            )));
        }
        let mut expanded = String::new();
        caps.expand(replacement, &mut expanded);
        let match_len = m.end().saturating_sub(m.start());
        projected_len = projected_len
            .saturating_sub(match_len)
            .saturating_add(expanded.len());
        if projected_len > MAX_REPLACE_OUTPUT_BYTES {
            return Err(SearchError::LimitExceeded(
                "replacement output exceeds 64 MB safety cap".to_owned(),
            ));
        }
        edits.push((m.start(), m.end(), expanded));
    }

    let count = edits.len();
    if count == 0 {
        return Ok(0);
    }
    let mut updated = haystack;
    for (start, end, new_text) in edits.into_iter().rev() {
        if start <= end
            && end <= updated.len()
            && updated.is_char_boundary(start)
            && updated.is_char_boundary(end)
        {
            updated.replace_range(start..end, &new_text);
        }
    }
    doc.replace_all_atomic(&updated)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_wal_path(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("openpad-plus-search_{tag}_{nanos}.wal"))
    }

    #[test]
    fn find_all_supports_lookahead() -> Result<(), Box<dyn std::error::Error>> {
        let wal = temp_wal_path("lookahead");
        let doc = Document::recover("foo1 bar2 foo3", &wal)?;
        let spans = find_all(&doc, r"foo(?=\d)")?;
        assert_eq!(spans, vec![(0, 3), (10, 13)]);
        let _ = std::fs::remove_file(wal);
        Ok(())
    }

    #[test]
    fn replace_all_with_capture_groups() -> Result<(), Box<dyn std::error::Error>> {
        let wal = temp_wal_path("replace");
        let mut doc = Document::recover("a=1 b=2", &wal)?;
        let count = replace_all(&mut doc, r"(\w+)=(\d+)", "$1:$2")?;
        assert_eq!(count, 2);
        assert_eq!(doc.as_string(), "a:1 b:2");
        let _ = std::fs::remove_file(wal);
        Ok(())
    }

    #[test]
    fn redos_backtracking_hits_limit_gracefully() {
        // Classic catastrophic backtracking pattern with lookahead forcing fancy-regex VM.
        let evil = format!("{}!", "a".repeat(32));
        let res = find_all_str(&evil, r"(?=a)(a+)+$");
        assert!(res.is_err());
    }
}
