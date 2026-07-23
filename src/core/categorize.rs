use crate::core::config::{CategoryRule, MatchKind};
use crate::core::fs_model::FileEntry;

// Pure logic, no GTK imports (matches fs_model.rs/file_ops.rs layering
// discipline). `gio::content_type_guess` is used for MIME-prefix matching -
// that's the same content-type API already used in file_view.rs /
// properties_dialog.rs, not GTK widget code, so it doesn't violate the
// "no GTK" constraint here.

/// Classifies `entry` against `rules`, returning the highest-priority
/// (lowest `order`) *enabled* rule that matches, or `None` if no enabled
/// rule matches. "First match wins" is defined by each rule's `order`
/// field, not by the input slice's iteration order - callers don't need to
/// pre-sort `rules` before calling this.
pub fn classify<'a>(entry: &FileEntry, rules: &'a [CategoryRule]) -> Option<&'a CategoryRule> {
    rules
        .iter()
        .filter(|rule| rule.enabled && rule_matches(entry, rule))
        .min_by_key(|rule| rule.order)
}

fn rule_matches(entry: &FileEntry, rule: &CategoryRule) -> bool {
    match &rule.match_kind {
        MatchKind::Extensions(exts) => {
            let Some(ext) = entry.path.extension().and_then(|e| e.to_str()) else {
                return false;
            };
            let ext = ext.to_lowercase();
            exts.iter().any(|e| e.to_lowercase() == ext)
        }
        MatchKind::MimePrefixes(prefixes) => {
            // gio's content_type_guess returns MIME strings directly on
            // Linux (e.g. "image/png"), so a plain string-prefix match is
            // safe here even though "content type" isn't 1:1 with "MIME
            // type" on every platform GLib supports.
            let (content_type, _uncertain) =
                gio::content_type_guess(Some(&entry.name), None::<&[u8]>);
            prefixes
                .iter()
                .any(|prefix| content_type.as_str().starts_with(prefix.as_str()))
        }
    }
}
