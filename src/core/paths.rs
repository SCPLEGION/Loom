use std::path::PathBuf;

/// Expands a leading `~` (bare, or followed by `/...`) to the user's home
/// directory. Kept GTK-free (per this crate's `core/` layering rule) so it
/// can be shared between `main.rs` (CLI directory argument, where launchers like a
/// `.desktop` `Exec=` line pass `~` through unexpanded) and the address
/// bar (`ui::window::build_tab`) without either depending on the other.
/// `~user`-style expansion is deliberately not supported - not worth the
/// extra `/etc/passwd` lookup.
pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
        && let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
    {
        return if rest.is_empty() {
            home
        } else {
            home.join(rest.trim_start_matches('/'))
        };
    }
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_tilde_expands_home_prefix_only() {
        let home = directories::BaseDirs::new()
            .unwrap()
            .home_dir()
            .to_path_buf();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/Documents"), home.join("Documents"));
        assert_eq!(expand_tilde("/etc"), PathBuf::from("/etc"));
        assert_eq!(
            expand_tilde("relative/path"),
            PathBuf::from("relative/path")
        );
        // `~user` is not expanded - falls through as a literal path.
        assert_eq!(expand_tilde("~root/x"), PathBuf::from("~root/x"));
    }
}
