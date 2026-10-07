//! Serialization/parsing of the file-clipboard payloads other apps
//! understand: `x-special/gnome-copied-files` (Nautilus, Thunar, Dolphin,
//! PCManFM...), `text/uri-list`, and plain newline-joined paths. Kept
//! GTK-free so the formats are unit-testable; `AppState` only moves the
//! resulting strings/bytes to and from the GDK clipboard.

use std::path::{Path, PathBuf};

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};

pub const MIME_GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
pub const MIME_URI_LIST: &str = "text/uri-list";

/// Everything except RFC 3986 unreserved characters and `/` gets escaped,
/// so a filename containing `#`, `?`, `%` or spaces round-trips.
const PATH_ESCAPE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b']')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// `/home/me/a b.txt` -> `file:///home/me/a%20b.txt`.
pub fn path_to_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    format!(
        "file://{}",
        utf8_percent_encode_bytes(path.as_os_str().as_bytes())
    )
}

// Non-UTF-8 file names are legal on Linux; percent-encode raw bytes rather
// than lossily converting so the path survives the round trip.
fn utf8_percent_encode_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => utf8_percent_encode(s, PATH_ESCAPE).to_string(),
        Err(_) => percent_encoding::percent_encode(bytes, PATH_ESCAPE).to_string(),
    }
}

/// `text/uri-list` body: one URI per line (CRLF per RFC 2483).
pub fn uri_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| path_to_uri(p))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// `x-special/gnome-copied-files` body: `copy` or `cut`, then one URI per
/// line (LF separated, no trailing newline).
pub fn gnome_copied_files(paths: &[PathBuf], cut: bool) -> String {
    let mut out = String::from(if cut { "cut" } else { "copy" });
    for p in paths {
        out.push('\n');
        out.push_str(&path_to_uri(p));
    }
    out
}

/// Plain-text fallback for pasting into editors/terminals.
pub fn plain_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses a `file://` URI (optionally with an empty or `localhost`
/// authority) into a path. Anything else - `http:`, `smb:`, a bare path -
/// is `None`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.trim().strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes: Vec<u8> = percent_decode_str(rest).collect();
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Parses either clipboard payload. Returns `(is_cut, paths)`; a plain
/// `text/uri-list` has no cut/copy header and so counts as a copy. Lines
/// starting with `#` (uri-list comments), blank lines, the `copy`/`cut`
/// header and non-`file:` URIs are ignored. `None` when no path survives.
pub fn parse_file_payload(text: &str) -> Option<(bool, Vec<PathBuf>)> {
    let mut cut = false;
    let mut paths = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if i == 0 && (line == "copy" || line == "cut") {
            cut = line == "cut";
            continue;
        }
        if let Some(path) = uri_to_path(line) {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some((cut, paths))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_escapes_special_characters() {
        assert_eq!(
            path_to_uri(Path::new("/home/me/a b#c%.txt")),
            "file:///home/me/a%20b%23c%25.txt"
        );
    }

    #[test]
    fn round_trips_through_gnome_format() {
        let paths = vec![
            PathBuf::from("/tmp/a b.txt"),
            PathBuf::from("/tmp/ünï/#x?.md"),
        ];
        let text = gnome_copied_files(&paths, true);
        assert!(text.starts_with("cut\nfile:///tmp/a%20b.txt\n"));
        assert_eq!(parse_file_payload(&text), Some((true, paths)));
    }

    #[test]
    fn uri_list_defaults_to_copy_and_skips_comments_and_foreign_uris() {
        let text = "# a comment\r\nfile:///tmp/one%20two\r\nhttp://example.com/x\r\n\r\nsmb://srv/share\r\nfile://localhost/tmp/three\r\n";
        assert_eq!(
            parse_file_payload(text),
            Some((
                false,
                vec![PathBuf::from("/tmp/one two"), PathBuf::from("/tmp/three")]
            ))
        );
    }

    #[test]
    fn copy_header_is_recognised() {
        assert_eq!(
            parse_file_payload("copy\nfile:///tmp/a"),
            Some((false, vec![PathBuf::from("/tmp/a")]))
        );
    }

    #[test]
    fn nothing_usable_is_none() {
        assert_eq!(parse_file_payload("hello world"), None);
        assert_eq!(parse_file_payload("copy\nhttp://x/y"), None);
        assert_eq!(parse_file_payload(""), None);
        assert_eq!(uri_to_path("file://remotehost/tmp/a"), None);
    }

    #[test]
    fn plain_and_uri_list_formats() {
        let paths = vec![PathBuf::from("/a"), PathBuf::from("/b c")];
        assert_eq!(plain_paths(&paths), "/a\n/b c");
        assert_eq!(uri_list(&paths), "file:///a\r\nfile:///b%20c");
    }
}
