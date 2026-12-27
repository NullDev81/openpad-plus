use chardetng::EncodingDetector;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    Cr,
}

/// Detects the encoding of `bytes` using `chardetng` and decodes to UTF-8 via `encoding_rs`.
/// Returns `(decoded_text, encoding_name)`.
pub fn decode_to_utf8(bytes: &[u8]) -> (String, &'static str) {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return (s.to_owned(), "UTF-8");
    }
    let mut detector = EncodingDetector::new();
    detector.feed(bytes, true);
    let encoding = detector.guess(None, true);
    let (decoded, _, _) = encoding.decode(bytes);
    (decoded.into_owned(), encoding.name())
}

/// Detects the dominant line ending in `text`, defaulting to `LineEnding::Lf`.
pub fn detect_line_ending(text: &str) -> LineEnding {
    let mut crlf = 0usize;
    let mut lf = 0usize;
    let mut cr = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                crlf += 1;
                i += 2;
            }
            b'\r' => {
                cr += 1;
                i += 1;
            }
            b'\n' => {
                lf += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }

    if crlf >= lf && crlf >= cr && crlf > 0 {
        LineEnding::Crlf
    } else if cr > lf && cr > 0 {
        LineEnding::Cr
    } else {
        LineEnding::Lf
    }
}

/// Normalizes all `CRLF`, `CR`, and `LF` line endings in `text` to `target`.
pub fn normalize_line_endings(text: &str, target: LineEnding) -> String {
    let sep = match target {
        LineEnding::Lf => "\n",
        LineEnding::Crlf => "\r\n",
        LineEnding::Cr => "\r",
    };

    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(sep);
            }
            '\n' => out.push_str(sep),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_utf8_and_windows1252() {
        let (s, enc) = decode_to_utf8("OpenPad+ UTF-8".as_bytes());
        assert_eq!(s, "OpenPad+ UTF-8");
        assert_eq!(enc, "UTF-8");

        // Windows-1252 encoded "café"
        let (decoded, name) = decode_to_utf8(&[b'c', b'a', b'f', 0xE9]);
        assert!(decoded.contains("caf"));
        assert!(!name.is_empty());
    }

    #[test]
    fn detect_and_normalize_line_endings() {
        assert_eq!(detect_line_ending("a\r\nb\r\n"), LineEnding::Crlf);
        assert_eq!(detect_line_ending("a\rb\rc"), LineEnding::Cr);
        assert_eq!(detect_line_ending("a\nb\n"), LineEnding::Lf);

        let mixed = "a\r\nb\rc\nd";
        assert_eq!(normalize_line_endings(mixed, LineEnding::Lf), "a\nb\nc\nd");
        assert_eq!(
            normalize_line_endings(mixed, LineEnding::Crlf),
            "a\r\nb\r\nc\r\nd"
        );
        assert_eq!(normalize_line_endings(mixed, LineEnding::Cr), "a\rb\rc\rd");
    }
}
