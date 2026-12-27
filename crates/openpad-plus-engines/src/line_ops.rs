use std::collections::HashSet;

fn split_lines_preserve_ending(text: &str) -> (Vec<&str>, &'static str, bool) {
    let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let has_trailing_newline = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();
    (lines, ending, has_trailing_newline)
}

fn join_lines_preserve_ending(lines: &[&str], ending: &str, has_trailing_newline: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join(ending);
    if has_trailing_newline {
        out.push_str(ending);
    }
    out
}

/// Sorts lines lexicographically (ascending or descending), preserving line endings.
pub fn sort_lines(text: &str, descending: bool) -> String {
    let (mut lines, ending, trailing) = split_lines_preserve_ending(text);
    lines.sort_unstable();
    if descending {
        lines.reverse();
    }
    join_lines_preserve_ending(&lines, ending, trailing)
}

/// Removes duplicate lines while preserving first-occurrence order.
pub fn deduplicate_lines(text: &str) -> String {
    let (lines, ending, trailing) = split_lines_preserve_ending(text);
    let mut seen = HashSet::with_capacity(lines.len());
    let unique: Vec<&str> = lines.into_iter().filter(|&l| seen.insert(l)).collect();
    join_lines_preserve_ending(&unique, ending, trailing)
}

/// Removes empty and whitespace-only lines.
pub fn remove_empty_lines(text: &str) -> String {
    let (lines, ending, trailing) = split_lines_preserve_ending(text);
    let non_empty: Vec<&str> = lines.into_iter().filter(|l| !l.trim().is_empty()).collect();
    join_lines_preserve_ending(&non_empty, ending, trailing)
}

/// Trims trailing whitespace (spaces, tabs, etc.) from each line.
pub fn trim_trailing_whitespace(text: &str) -> String {
    let (lines, ending, trailing) = split_lines_preserve_ending(text);
    let trimmed: Vec<&str> = lines.into_iter().map(str::trim_end).collect();
    join_lines_preserve_ending(&trimmed, ending, trailing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sort_lines() {
        assert_eq!(sort_lines("c\na\nb\n", false), "a\nb\nc\n");
        assert_eq!(sort_lines("c\na\nb", true), "c\nb\na");
        assert_eq!(sort_lines("", false), "");
    }

    #[test]
    fn test_deduplicate_lines() {
        assert_eq!(deduplicate_lines("b\na\nb\nc\na\n"), "b\na\nc\n");
        assert_eq!(deduplicate_lines("x\nx"), "x");
    }

    #[test]
    fn test_remove_empty_lines() {
        assert_eq!(remove_empty_lines("a\n\n   \nb\t\n\nc"), "a\nb\t\nc");
        assert_eq!(remove_empty_lines("\n  \n\t\n"), "");
    }

    #[test]
    fn test_trim_trailing_whitespace() {
        assert_eq!(
            trim_trailing_whitespace("foo   \nbar\t\n  baz  \n"),
            "foo\nbar\n  baz\n"
        );
        assert_eq!(trim_trailing_whitespace("a\r\nb  \r\n"), "a\r\nb\r\n");
    }
}
