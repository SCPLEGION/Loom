//! Pure file-name helpers shared by the single and bulk rename dialogs:
//! stem/extension splitting, the stem selection range, case transforms and
//! the prefix/suffix/regex composition. No GTK, no I/O.

use regex::Regex;

/// Byte index where the extension (including its dot) starts, or `None`
/// when the name has no extension. A leading dot (`.bashrc`) is part of the
/// stem, not an extension separator; a trailing dot has no extension.
fn ext_dot(name: &str) -> Option<usize> {
    let idx = name.rfind('.')?;
    if idx == 0 || idx + 1 == name.len() {
        None
    } else {
        Some(idx)
    }
}

/// Splits `name` into `(stem, ext_with_dot)`; the extension is `""` when none.
pub fn split_stem_ext(name: &str) -> (&str, &str) {
    match ext_dot(name) {
        Some(idx) => name.split_at(idx),
        None => (name, ""),
    }
}

/// Character range `(start, end)` to preselect in the rename entry. GTK's
/// `select_region` takes *character* offsets, not bytes. Folders always
/// select the whole name, since a dot in a folder name is rarely an
/// extension.
pub fn stem_selection(name: &str, is_dir: bool) -> (i32, i32) {
    let total = name.chars().count() as i32;
    if is_dir {
        return (0, total);
    }
    match ext_dot(name) {
        Some(idx) => (0, name[..idx].chars().count() as i32),
        None => (0, total),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CaseTransform {
    #[default]
    Keep,
    Lower,
    Upper,
    Title,
}

pub fn apply_case(text: &str, case: CaseTransform) -> String {
    match case {
        CaseTransform::Keep => text.to_string(),
        CaseTransform::Lower => text.to_lowercase(),
        CaseTransform::Upper => text.to_uppercase(),
        CaseTransform::Title => {
            let mut out = String::with_capacity(text.len());
            let mut at_word_start = true;
            for c in text.chars() {
                if c.is_alphanumeric() {
                    if at_word_start {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    at_word_start = false;
                } else {
                    out.push(c);
                    at_word_start = true;
                }
            }
            out
        }
    }
}

/// Find/replace over the full name. `Err` carries the regex error message.
pub fn find_replace(
    name: &str,
    find: &str,
    replace: &str,
    use_regex: bool,
) -> Result<String, String> {
    if find.is_empty() {
        return Ok(name.to_string());
    }
    if use_regex {
        // The regex crate's message is a multi-line caret diagram; the last
        // line is the human-readable part.
        let re = Regex::new(find).map_err(|e| {
            e.to_string()
                .lines()
                .last()
                .unwrap_or("")
                .trim()
                .to_string()
        })?;
        Ok(re.replace_all(name, replace).into_owned())
    } else {
        Ok(name.replace(find, replace))
    }
}

/// Applies the case transform to the stem only (extension case is kept),
/// then wraps the stem in `prefix`/`suffix`; the suffix lands before the
/// extension.
pub fn decorate(name: &str, case: CaseTransform, prefix: &str, suffix: &str) -> String {
    let (stem, ext) = split_stem_ext(name);
    format!("{prefix}{}{suffix}{ext}", apply_case(stem, case))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_handles_dotfiles_and_multi_dots() {
        assert_eq!(split_stem_ext("a.txt"), ("a", ".txt"));
        assert_eq!(split_stem_ext("a.tar.gz"), ("a.tar", ".gz"));
        assert_eq!(split_stem_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_stem_ext("README"), ("README", ""));
        assert_eq!(split_stem_ext("odd."), ("odd.", ""));
        assert_eq!(split_stem_ext(".hidden.txt"), (".hidden", ".txt"));
    }

    #[test]
    fn stem_selection_uses_char_offsets() {
        assert_eq!(stem_selection("report.pdf", false), (0, 6));
        assert_eq!(stem_selection("zażółć.txt", false), (0, 6));
        assert_eq!(stem_selection("a.tar.gz", false), (0, 5));
        assert_eq!(stem_selection(".bashrc", false), (0, 7));
        assert_eq!(stem_selection("Makefile", false), (0, 8));
        assert_eq!(stem_selection("my.folder", true), (0, 9));
        assert_eq!(stem_selection("日本語.txt", false), (0, 3));
        assert_eq!(stem_selection("", false), (0, 0));
    }

    #[test]
    fn case_transforms() {
        assert_eq!(
            apply_case("Hello World", CaseTransform::Lower),
            "hello world"
        );
        assert_eq!(
            apply_case("Hello World", CaseTransform::Upper),
            "HELLO WORLD"
        );
        assert_eq!(
            apply_case("hELLO wORLD-foo_bar", CaseTransform::Title),
            "Hello World-Foo_Bar"
        );
        assert_eq!(apply_case("MiXed", CaseTransform::Keep), "MiXed");
        assert_eq!(apply_case("żółw", CaseTransform::Upper), "ŻÓŁW");
    }

    #[test]
    fn decorate_keeps_extension_case_and_puts_suffix_before_it() {
        assert_eq!(
            decorate("Photo One.JPG", CaseTransform::Lower, "", ""),
            "photo one.JPG"
        );
        assert_eq!(
            decorate("a.tar.gz", CaseTransform::Upper, "pre_", "_post"),
            "pre_A.TAR_post.gz"
        );
        assert_eq!(
            decorate("README", CaseTransform::Keep, "x", "y"),
            "xREADMEy"
        );
        assert_eq!(
            decorate(".bashrc", CaseTransform::Upper, "", "_bak"),
            ".BASHRC_bak"
        );
    }

    #[test]
    fn find_replace_literal_and_regex() {
        assert_eq!(find_replace("a.b.c", ".", "-", false).unwrap(), "a-b-c");
        assert_eq!(find_replace("a.b.c", ".", "-", true).unwrap(), "-----");
        assert_eq!(
            find_replace("IMG_0042.jpg", r"IMG_(\d+)", "Photo-$1", true).unwrap(),
            "Photo-0042.jpg"
        );
        assert_eq!(find_replace("abc", "", "X", true).unwrap(), "abc");
        assert!(
            !find_replace("abc", "(", "X", true)
                .unwrap_err()
                .contains('\n')
        );
    }
}
