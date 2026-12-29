/// A single formatted row in the paginated hex table: `offset | 16 hex bytes | ASCII`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexRow {
    pub offset: String,
    pub hex: String,
    pub ascii: String,
}

/// Formats a page of bytes as rows of 16 bytes each (`offset | hex | ASCII`).
pub fn format_hex_page(bytes: &[u8], page: usize, rows_per_page: usize) -> Vec<HexRow> {
    if bytes.is_empty() || rows_per_page == 0 {
        return Vec::new();
    }
    let page_bytes = rows_per_page.saturating_mul(16);
    let start = page.saturating_mul(page_bytes);
    if start >= bytes.len() {
        return Vec::new();
    }
    let end = start.saturating_add(page_bytes).min(bytes.len());
    format_hex_rows(&bytes[start..end], start)
}

/// Formats a byte slice directly as `"OFFSET | 16 hex bytes | ASCII"` strings without cloning
/// the entire buffer.
pub fn format_hex_slice(base_offset: usize, slice: &[u8]) -> Vec<String> {
    format_hex_rows(slice, base_offset)
        .into_iter()
        .map(|r| format!("{} | {:<47} | {}", r.offset, r.hex, r.ascii))
        .collect()
}

/// Formats `bytes` starting from `base_offset` into structured `HexRow` entries.
pub fn format_hex_rows(bytes: &[u8], base_offset: usize) -> Vec<HexRow> {
    bytes
        .chunks(16)
        .enumerate()
        .map(|(row_idx, chunk)| {
            let offset = format!(
                "{:08X}",
                base_offset.saturating_add(row_idx.saturating_mul(16))
            );
            let mut hex = String::with_capacity(48);
            let mut ascii = String::with_capacity(16);

            for i in 0..16 {
                if i == 8 {
                    hex.push(' ');
                }
                if let Some(&b) = chunk.get(i) {
                    hex.push_str(&format!("{b:02X} "));
                    if (0x20..=0x7E).contains(&b) {
                        ascii.push(b as char);
                    } else {
                        ascii.push('.');
                    }
                } else {
                    hex.push_str("   ");
                    ascii.push(' ');
                }
            }

            HexRow {
                offset,
                hex: hex.trim_end().to_owned(),
                ascii,
            }
        })
        .collect()
}

pub fn total_hex_pages(byte_len: usize, rows_per_page: usize) -> usize {
    if byte_len == 0 || rows_per_page == 0 {
        return 1;
    }
    byte_len.div_ceil(rows_per_page.saturating_mul(16).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_hex_and_ascii_rows() {
        let data = b"OpenPad+ 0123456\n";
        let rows = format_hex_page(data, 0, 4);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].offset, "00000000");
        assert!(rows[0].hex.starts_with("4F 70 65 6E"));
        assert_eq!(rows[0].ascii, "OpenPad+ 0123456");
        assert_eq!(rows[1].offset, "00000010");
        assert!(rows[1].hex.starts_with("0A"));
        assert_eq!(rows[1].ascii.trim_end(), ".");
    }

    #[test]
    fn pagination_bounds() {
        let data = vec![0x41u8; 40];
        assert_eq!(total_hex_pages(data.len(), 2), 2);
        assert_eq!(format_hex_page(&data, 0, 2).len(), 2);
        assert_eq!(format_hex_page(&data, 1, 2).len(), 1);
        assert!(format_hex_page(&data, 2, 2).is_empty());
    }

    #[test]
    fn format_hex_slice_returns_formatted_lines() {
        let lines = format_hex_slice(0x20, b"Rust");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("00000020 | 52 75 73 74"));
        assert!(lines[0].contains("| Rust"));
    }

    #[test]
    fn handles_extreme_offsets_and_empty_inputs() {
        let lines = format_hex_slice(usize::MAX, b"AB");
        assert_eq!(lines.len(), 1);
        assert!(format_hex_page(b"", 0, 10).is_empty());
        assert!(format_hex_page(b"abc", 0, 0).is_empty());
        assert_eq!(total_hex_pages(0, 0), 1);
    }
}
