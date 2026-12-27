use similar::{Algorithm, ChangeTag, TextDiff};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffTag {
    Equal,
    Delete,
    Insert,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub tag: DiffTag,
    pub text: String,
}

/// Computes a Myers line-diff between `old` and `new`.
pub fn line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .diff_lines(old, new);

    diff.iter_all_changes()
        .map(|change| {
            let tag = match change.tag() {
                ChangeTag::Equal => DiffTag::Equal,
                ChangeTag::Delete => DiffTag::Delete,
                ChangeTag::Insert => DiffTag::Insert,
            };
            DiffLine {
                tag,
                text: change.value().to_owned(),
            }
        })
        .collect()
}

/// Caches Myers line diffs keyed by `(left_version, right_version, left_len, right_len)`
/// so switching to/from Split Diff never recomputes unchanged buffers.
#[derive(Debug, Default)]
pub struct DiffCache {
    key: Option<(u64, u64, usize, usize)>,
    lines: Vec<DiffLine>,
}

impl DiffCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn diff_cached(
        &mut self,
        left_version: u64,
        right_version: u64,
        left: &str,
        right: &str,
    ) -> &[DiffLine] {
        let new_key = (left_version, right_version, left.len(), right.len());
        if self.key != Some(new_key) {
            self.lines = line_diff(left, right);
            self.key = Some(new_key);
        }
        &self.lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn myers_line_diff_basic() {
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\nd\n";
        let lines = line_diff(old, new);
        assert_eq!(
            lines,
            vec![
                DiffLine {
                    tag: DiffTag::Equal,
                    text: "a\n".to_owned(),
                },
                DiffLine {
                    tag: DiffTag::Delete,
                    text: "b\n".to_owned(),
                },
                DiffLine {
                    tag: DiffTag::Insert,
                    text: "B\n".to_owned(),
                },
                DiffLine {
                    tag: DiffTag::Equal,
                    text: "c\n".to_owned(),
                },
                DiffLine {
                    tag: DiffTag::Insert,
                    text: "d\n".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn diff_cache_reuses_unchanged_versions() {
        let mut cache = DiffCache::new();
        let a = cache.diff_cached(1, 1, "a\n", "b\n").to_vec();
        // Same key returns cached slice without recomputing.
        let b = cache.diff_cached(1, 1, "x\n", "y\n").to_vec();
        assert_eq!(a, b);

        // Updated version recomputes.
        let c = cache.diff_cached(1, 2, "a\n", "a\n").to_vec();
        assert_eq!(
            c,
            vec![DiffLine {
                tag: DiffTag::Equal,
                text: "a\n".to_owned(),
            }]
        );
    }
}
