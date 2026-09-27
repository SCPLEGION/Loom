use std::cell::RefCell;

use libadwaita as adw;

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
///
/// Also picks the app-wide `adw::ColorScheme` to go with `theme_id`: both
/// built-in presets are dark, so they force `ForceDark` (same as this app
/// always did before this function owned the decision - see `main.rs`,
/// which used to hardcode `ForceDark` unconditionally regardless of
/// `theme_id`, so "System Default" could never actually be light). A
/// custom theme forces dark or light based on its own `bg`'s luminance.
/// `None` ("System Default") hands the decision back to
/// `ColorScheme::Default`, which follows the desktop's own light/dark
/// setting - the one case that couldn't work at all while `main.rs` forced
/// `ForceDark` up front.
pub fn apply_theme(theme_id: Option<&str>, custom_themes: &[crate::core::theme::CustomTheme]) {
    let matched_custom_theme = |id: &str| {
        id.strip_prefix("custom:")
            .and_then(|numeric| numeric.parse::<u64>().ok())
            .and_then(|parsed_id| custom_themes.iter().find(|theme| theme.id == parsed_id))
    };

    let color_scheme = match theme_id {
        Some("scp-legion") | Some("minimal") => adw::ColorScheme::ForceDark,
        // A missing/unparseable custom id (stale reference to a deleted
        // theme, corrupt config, etc.) falls back to following the system,
        // same as `None` - matching `preset_css` below, which likewise
        // applies no stylesheet for an id it can't resolve.
        Some(id) => matched_custom_theme(id)
            .map(|theme| {
                if crate::core::theme::is_dark_background(&theme.bg) {
                    adw::ColorScheme::ForceDark
                } else {
                    adw::ColorScheme::ForceLight
                }
            })
            .unwrap_or(adw::ColorScheme::Default),
        None => adw::ColorScheme::Default,
    };
    adw::StyleManager::default().set_color_scheme(color_scheme);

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
        Some(id) => {
            matched_custom_theme(id).map(|theme| crate::core::theme::generate_css(theme).into())
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell as StdRefCell;
    use std::rc::Rc;

    fn sample_custom_theme() -> crate::core::theme::CustomTheme {
        crate::core::theme::CustomTheme {
            id: 1,
            name: "Test Theme".to_string(),
            bg: "#09090B".to_string(),
            bg_alt: "#111114".to_string(),
            surface: "#18181C".to_string(),
            border: "#2A2A2F".to_string(),
            fg: "#E4E4E7".to_string(),
            fg_muted: "#71717A".to_string(),
            accent: "#4ADE80".to_string(),
            warning: "#FACC15".to_string(),
            destructive: "#EF4444".to_string(),
            corner_radius: 8,
            monospace: false,
        }
    }

    /// Loads `css` into a fresh `gtk::CssProvider` and returns every
    /// `parsing-error` message GTK's CSS parser reported -
    /// `CssProvider::load_from_string` never itself returns a `Result`, so
    /// this signal is the only mechanical way to catch a stylesheet typo
    /// before it silently no-ops rules in the running app.
    fn parse_errors(css: &str) -> Vec<String> {
        let provider = gtk::CssProvider::new();
        let errors: Rc<StdRefCell<Vec<String>>> = Rc::new(StdRefCell::new(Vec::new()));
        let errors_for_signal = errors.clone();
        provider.connect_parsing_error(move |_, section, error| {
            errors_for_signal
                .borrow_mut()
                .push(format!("{section:?}: {error}"));
        });
        provider.load_from_string(css);
        // The parsing-error closure above holds its own clone of `errors`
        // for as long as `provider`'s signal handler stays connected -
        // dropping `provider` here (parsing already happened synchronously
        // in `load_from_string`) releases that clone so the `try_unwrap`
        // below actually succeeds instead of panicking on refcount 2.
        drop(provider);
        Rc::try_unwrap(errors)
            .expect("no other clone of `errors` should outlive this function")
            .into_inner()
    }

    // Needs `gtk::init()` (a `CssProvider` requires a functioning GTK CSS
    // machinery) and a real display connection to actually parse, so - per
    // this crate's test conventions (see `ui::recent_dialog`) - this
    // self-skips rather than `#[ignore]`s when neither is available; CI
    // runs under `xvfb-run`, so it does run for real there.
    // `run_on_gtk_test_thread` (not a bare `gtk::init()`) avoids the
    // cross-thread double-init panic other GTK-touching tests in this crate
    // already had to work around - see its doc comment in
    // `plugins::registry`.
    #[test]
    fn built_in_and_generated_stylesheets_parse_without_error() {
        let ran = crate::plugins::registry::run_on_gtk_test_thread(|| {
            let generated = crate::core::theme::generate_css(&sample_custom_theme());
            for (name, css) in [
                ("scp-legion.css", SCP_LEGION_CSS),
                ("minimal.css", MINIMAL_CSS),
                ("generated custom theme", generated.as_str()),
            ] {
                let errors = parse_errors(css);
                assert!(
                    errors.is_empty(),
                    "{name} had CSS parsing errors: {errors:?}"
                );
            }
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }
}
