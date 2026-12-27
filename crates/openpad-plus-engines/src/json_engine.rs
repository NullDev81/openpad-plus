pub use serde_json;
use serde_json::Value;

/// Hard ceiling on JSON input size parsed for validation/formatting/tree extraction (16 MB).
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling on nested container depth when extracting JSON Tree paths/entries.
pub const MAX_JSON_DEPTH: usize = 64;
/// Hard ceiling on extracted JSON Tree entries so huge documents cannot freeze the UI.
pub const MAX_JSON_PATHS: usize = 10_000;

fn parse_bounded(input: &str) -> Result<Value, serde_json::Error> {
    if input.len() > MAX_JSON_BYTES {
        return Err(serde_json::Error::io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "JSON exceeds 16 MB safety limit",
        )));
    }
    serde_json::from_str(input)
}

/// Validates that `input` is well-formed JSON (bounded by `MAX_JSON_BYTES`).
pub fn validate(input: &str) -> Result<(), serde_json::Error> {
    let _: Value = parse_bounded(input)?;
    Ok(())
}

/// Pretty-prints JSON with 2-space indentation.
pub fn format_pretty(input: &str) -> Result<String, serde_json::Error> {
    let value: Value = parse_bounded(input)?;
    serde_json::to_string_pretty(&value)
}

/// Minifies JSON to its compact representation.
pub fn minify(input: &str) -> Result<String, serde_json::Error> {
    let value: Value = parse_bounded(input)?;
    serde_json::to_string(&value)
}

/// Extracts all JSONPath-style keys (e.g., `$.user`, `$.user.name`, `$.items[0]`) iteratively
/// with explicit depth and entry caps to prevent stack overflow and UI freezes.
pub fn extract_paths(input: &str) -> Result<Vec<String>, serde_json::Error> {
    Ok(extract_entries(input)?
        .into_iter()
        .map(|(p, _)| p)
        .collect())
}

/// Extracts `(json_path, compact_value_summary)` in a single bounded, iterative pass (O(N))
/// so callers never reparse the document once per key.
pub fn extract_entries(input: &str) -> Result<Vec<(String, String)>, serde_json::Error> {
    let root: Value = parse_bounded(input)?;
    let mut entries = Vec::new();
    let mut stack: Vec<(String, &Value, usize)> = vec![("$".to_owned(), &root, 0)];

    while let Some((prefix, value, depth)) = stack.pop() {
        if entries.len() >= MAX_JSON_PATHS || depth >= MAX_JSON_DEPTH {
            continue;
        }
        match value {
            Value::Object(map) => {
                // Push in reverse so pop order matches document order.
                for (k, v) in map.iter().rev() {
                    let path = format!("{prefix}.{k}");
                    stack.push((path.clone(), v, depth + 1));
                    let summary = summarize_value(v);
                    entries.push((path, summary));
                    if entries.len() >= MAX_JSON_PATHS {
                        break;
                    }
                }
            }
            Value::Array(arr) => {
                for (idx, v) in arr.iter().enumerate().rev() {
                    let path = format!("{prefix}[{idx}]");
                    stack.push((path.clone(), v, depth + 1));
                    let summary = summarize_value(v);
                    entries.push((path, summary));
                    if entries.len() >= MAX_JSON_PATHS {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(entries)
}

fn summarize_value(v: &Value) -> String {
    match v {
        Value::Object(m) => format!("{{{}}}", m.len()),
        Value::Array(a) => format!("[{}]", a.len()),
        other => {
            let s = other.to_string();
            if s.len() > 160 {
                let mut end = 160;
                while end > 0 && !s.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}…", &s[..end])
            } else {
                s
            }
        }
    }
}

/// Resolves a simple JSONPath expression supporting `$`, `.key`, and `[index]`.
pub fn query_path(input: &str, path: &str) -> Result<Option<Value>, serde_json::Error> {
    let root: Value = parse_bounded(input)?;
    let mut cur = &root;
    let rest = path.strip_prefix('$').unwrap_or(path);
    let bytes = rest.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                    i += 1;
                }
                if !rest.is_char_boundary(start) || !rest.is_char_boundary(i) {
                    return Ok(None);
                }
                let key = &rest[start..i];
                if key.is_empty() {
                    return Ok(None);
                }
                match cur.get(key) {
                    Some(v) => cur = v,
                    None => return Ok(None),
                }
            }
            b'[' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                if i >= bytes.len() || !rest.is_char_boundary(start) || !rest.is_char_boundary(i) {
                    return Ok(None);
                }
                let Ok(idx) = rest[start..i].parse::<usize>() else {
                    return Ok(None);
                };
                i += 1;
                match cur.get(idx) {
                    Some(v) => cur = v,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        }
    }

    Ok(Some(cur.clone()))
}

/// Caches extracted JSON entries/paths and validation state keyed by `doc_version`.
#[derive(Debug, Default)]
pub struct JsonTreeCache {
    last_version: Option<u64>,
    paths: Vec<String>,
    entries: Vec<(String, String)>,
    error: Option<String>,
}

impl JsonTreeCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn refresh_inner(&mut self, doc_version: u64, input: &str) {
        if self.last_version != Some(doc_version) {
            match extract_entries(input) {
                Ok(entries) => {
                    self.paths = entries.iter().map(|(p, _)| p.clone()).collect();
                    self.entries = entries;
                    self.error = None;
                }
                Err(e) => {
                    self.paths.clear();
                    self.entries.clear();
                    self.error = Some(e.to_string());
                }
            }
            self.last_version = Some(doc_version);
        }
    }

    pub fn refresh_cached(&mut self, doc_version: u64, input: &str) -> Result<&[String], &str> {
        self.refresh_inner(doc_version, input);
        match self.error.as_deref() {
            None => Ok(&self.paths),
            Some(err) => Err(err),
        }
    }

    pub fn refresh_entries_cached(
        &mut self,
        doc_version: u64,
        input: &str,
    ) -> Result<&[(String, String)], &str> {
        self.refresh_inner(doc_version, input);
        match self.error.as_deref() {
            None => Ok(&self.entries),
            Some(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_format_and_minify() {
        let raw = r#"{ "a": 1, "b": [true, "hi"] }"#;
        assert!(validate(raw).is_ok());
        assert!(validate("{bad").is_err());

        let min = minify(raw).unwrap();
        assert_eq!(min, r#"{"a":1,"b":[true,"hi"]}"#);

        let pretty = format_pretty(&min).unwrap();
        assert!(pretty.contains("\n  \"a\": 1"));
    }

    #[test]
    fn extract_and_query_paths() {
        let raw = r#"{"user":{"name":"Ada"},"items":[{"id":7}]}"#;
        let paths = extract_paths(raw).unwrap();
        assert!(paths.contains(&"$.user.name".to_owned()));
        assert!(paths.contains(&"$.items[0].id".to_owned()));

        assert_eq!(
            query_path(raw, "$.user.name").unwrap(),
            Some(Value::String("Ada".to_owned()))
        );
        assert_eq!(
            query_path(raw, "$.items[0].id").unwrap(),
            Some(Value::from(7))
        );
        assert_eq!(query_path(raw, "$.missing").unwrap(), None);
    }

    #[test]
    fn json_tree_cache_tracks_version() {
        let mut cache = JsonTreeCache::new();
        let ok = cache.refresh_cached(1, r#"{"k":1}"#).unwrap().to_vec();
        assert_eq!(ok, vec!["$.k"]);
        // Same version returns cached Ok even if input is invalid.
        assert_eq!(cache.refresh_cached(1, "{bad").unwrap(), ok.as_slice());
        // New version updates cache with validation error.
        assert!(cache.refresh_cached(2, "{bad").is_err());
    }

    #[test]
    fn deeply_nested_and_massive_json_fail_or_cap_safely() {
        let deep = format!("{}1{}", "[".repeat(512), "]".repeat(512));
        assert!(validate(&deep).is_err());
        assert!(extract_entries(&deep).is_err());

        // 15,000-element array caps extracted entries at MAX_JSON_PATHS without freezing.
        let mut big_arr = String::from("[");
        for i in 0..15_000 {
            if i > 0 {
                big_arr.push(',');
            }
            big_arr.push('1');
        }
        big_arr.push(']');
        let entries = extract_entries(&big_arr).unwrap();
        assert_eq!(entries.len(), MAX_JSON_PATHS);

        // Oversized input (> MAX_JSON_BYTES) fails cleanly without allocating a DOM.
        let huge = " ".repeat(MAX_JSON_BYTES + 1);
        assert!(validate(&huge).is_err());
    }
}
