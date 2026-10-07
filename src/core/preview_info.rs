//! One-line metadata summaries shown under the preview pane. Pure string
//! building (no GTK), so the wording is unit-tested here.

use crate::core::fs_model::format_size;

/// Bytes of a text file the preview loads at most; the "first 512 KB" note
/// is keyed off the same constant so the two can't drift apart.
pub const PREVIEW_MAX_TEXT_BYTES: u64 = 512 * 1024;

/// Lines in `text`, counting a final unterminated line.
pub fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.matches('\n').count() + usize::from(!text.ends_with('\n'))
}

/// Whether `bytes` is UTF-8. A multi-byte character cut in half by the
/// preview truncation is not an encoding problem, so it is tolerated when
/// `truncated`.
pub fn is_utf8(bytes: &[u8], truncated: bool) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => truncated && e.error_len().is_none(),
    }
}

/// `"123 lines · UTF-8 · 4.1 KB"`, or `"first 512 KB · 99 lines · ..."` when
/// only the head of a larger file was loaded.
pub fn text_summary(bytes: &[u8], truncated: bool, total_size: u64) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines = count_lines(&text);
    let encoding = if is_utf8(bytes, truncated) {
        "UTF-8"
    } else {
        "non-UTF-8"
    };
    let noun = if lines == 1 { "line" } else { "lines" };
    let mut out = format!(
        "{lines} {noun} \u{b7} {encoding} \u{b7} {}",
        format_size(total_size)
    );
    if truncated {
        out = format!(
            "first {} \u{b7} {out}",
            format_size(PREVIEW_MAX_TEXT_BYTES).replace(".0 ", " ")
        );
    }
    out
}

/// `"1920 × 1080 · PNG · 2.3 MB"`.
pub fn image_summary(width: i32, height: i32, format: &str, size: u64) -> String {
    format!(
        "{width} \u{d7} {height} \u{b7} {} \u{b7} {}",
        format.to_uppercase(),
        format_size(size)
    )
}

pub fn folder_summary(items: usize) -> String {
    format!("{items} {}", if items == 1 { "item" } else { "items" })
}

pub fn other_summary(mime: &str, size: u64) -> String {
    format!("{mime} \u{b7} {}", format_size(size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_lines_with_and_without_trailing_newline() {
        assert_eq!(count_lines(""), 0);
        assert_eq!(count_lines("a"), 1);
        assert_eq!(count_lines("a\n"), 1);
        assert_eq!(count_lines("a\nb"), 2);
        assert_eq!(count_lines("a\n\nb\n"), 3);
    }

    #[test]
    fn text_summary_reports_lines_encoding_and_size() {
        assert_eq!(
            text_summary(b"a\nb\n", false, 4200),
            "2 lines \u{b7} UTF-8 \u{b7} 4.1 KB"
        );
        assert!(text_summary(&[0xff, 0xfe], false, 2).contains("non-UTF-8"));
    }

    #[test]
    fn truncated_text_is_flagged_and_split_char_still_counts_as_utf8() {
        // "é" is 0xC3 0xA9; keep only the first byte, as truncation might.
        let cut = [b'a', 0xC3];
        let s = text_summary(&cut, true, 10_000_000);
        assert!(s.starts_with("first 512 KB \u{b7} "), "{s}");
        assert!(s.contains("UTF-8") && !s.contains("non-UTF-8"));
        assert!(!is_utf8(&cut, false));
    }

    #[test]
    fn other_summaries() {
        assert_eq!(
            image_summary(1920, 1080, "png", 2_411_725),
            "1920 \u{d7} 1080 \u{b7} PNG \u{b7} 2.3 MB"
        );
        assert_eq!(folder_summary(1), "1 item");
        assert_eq!(folder_summary(5), "5 items");
        assert_eq!(
            other_summary("application/pdf", 0),
            "application/pdf \u{b7} 0 B"
        );
    }
}
