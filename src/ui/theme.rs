use std::cell::RefCell;

// Bundled into the binary rather than read from `data/` at runtime: only a
// couple of small preset stylesheets, so there's no real packaging benefit
// to a separate install path, and `include_str!` means a theme "just works"
// identically whether run from a source checkout or an installed binary,
// with zero extra install.sh/PKGBUILD bookkeeping.
const SCP_LEGION_CSS: &str = include_str!("../../data/themes/scp-legion.css");
const MINIMAL_CSS: &str = include_str!("../../data/themes/minimal.css");

thread_local! {
    // Every `gtk::CssProvider` `apply_theme` currently has active on the
    // default display, so a later call can remove exactly these before
    // adding whatever the new theme selection needs - GTK stacks style
    // providers, so without this a stale preset/custom.css would keep
    // affecting widgets even after switching away from it.
    static ACTIVE_PROVIDERS: RefCell<Vec<gtk::CssProvider>> = const { RefCell::new(Vec::new()) };
}

/// Applies `theme_id`'s preset CSS (`Settings.theme` - "scp-legion",
/// "minimal", or `None` for the system/libadwaita default) to the default
/// display, plus `~/.config/Loom/custom.css` if present - always layered
/// on top at `STYLE_PROVIDER_PRIORITY_USER` regardless of `theme_id`, so a
/// user can pick a preset, hand-write their own stylesheet from scratch
/// (no preset selected), or both (custom.css overriding individual rules
/// from whichever preset it's layered over). Call again after changing
/// `Settings.theme` (see `ui::settings_dialog`) to switch live; safe to
/// call repeatedly - always starts by removing whatever this function
/// previously added.
pub fn apply_theme(theme_id: Option<&str>, custom_themes: &[crate::core::theme::CustomTheme]) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };

    ACTIVE_PROVIDERS.with(|providers| {
        for provider in providers.borrow_mut().drain(..) {
            gtk::style_context_remove_provider_for_display(&display, &provider);
        }
    });

    let mut new_providers = Vec::new();

    // `Cow` because the two built-in presets are `&'static str` while a
    // custom theme's CSS is generated fresh into an owned `String`.
    let preset_css: Option<std::borrow::Cow<'static, str>> = match theme_id {
        Some("scp-legion") => Some(SCP_LEGION_CSS.into()),
        Some("minimal") => Some(MINIMAL_CSS.into()),
        // A missing/unparseable custom id (stale reference to a deleted
        // theme, corrupt config, etc.) silently falls through to "no
        // preset", same as an unrecognized static id above.
        Some(id) => id
            .strip_prefix("custom:")
            .and_then(|numeric| numeric.parse::<u64>().ok())
            .and_then(|parsed_id| custom_themes.iter().find(|theme| theme.id == parsed_id))
            .map(|theme| crate::core::theme::generate_css(theme).into()),
        None => None,
    };
    if let Some(css) = preset_css {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&css);
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        new_providers.push(provider);
    }

    if let Some(path) = custom_css_path()
        && let Ok(css) = std::fs::read_to_string(&path)
    {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&css);
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        new_providers.push(provider);
    }

    ACTIVE_PROVIDERS.with(|providers| *providers.borrow_mut() = new_providers);
}

/// `~/.config/Loom/custom.css` - the same `ProjectDirs` triple
/// `core::config`'s `config.json` and the plugins directory use, just a
/// sibling file the user hand-edits directly rather than app-managed
/// config data, so it isn't part of `Settings`'s JSON schema.
fn custom_css_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
        .map(|dirs| dirs.config_dir().join("custom.css"))
}

/// Every built-in theme id `apply_theme` recognizes, paired with its
/// display name - drives the Settings "Theme" dropdown
/// (`ui::settings_dialog`). `None` ("System Default") must stay first: it's
/// the default selection.
pub const THEME_CHOICES: &[(Option<&str>, &str)] = &[
    (None, "System Default"),
    (Some("minimal"), "Minimal"),
    (Some("scp-legion"), "SCP Legion"),
];
