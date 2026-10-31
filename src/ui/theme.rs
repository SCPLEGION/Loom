use std::cell::{Cell, RefCell};

use gtk::gio::prelude::*;
use libadwaita as adw;

// Bundled into the binary rather than read from `data/` at runtime: only a
// couple of small preset stylesheets, so there's no real packaging benefit
// to a separate install path, and `include_str!` means a theme "just works"
// identically whether run from a source checkout or an installed binary,
// with zero extra install.sh/PKGBUILD bookkeeping.
const SCP_LEGION_CSS: &str = include_str!("../../data/themes/scp-legion.css");
const MINIMAL_CSS: &str = include_str!("../../data/themes/minimal.css");

thread_local! {
    // Keeps the `custom.css` file monitor alive for the app's lifetime.
    static CSS_MONITOR: RefCell<Option<gtk::gio::FileMonitor>> = const { RefCell::new(None) };
    // Every `gtk::CssProvider` `apply_theme` currently has active on the
    // default display, so a later call can remove exactly these before
    // adding whatever the new theme selection needs - GTK stacks style
    // providers, so without this a stale preset/custom.css would keep
    // affecting widgets even after switching away from it.
    static ACTIVE_PROVIDERS: RefCell<Vec<gtk::CssProvider>> = const { RefCell::new(Vec::new()) };
    // True while the theme editor's live preview is on screen. The
    // dark-notify and custom.css handlers skip re-applying the saved config
    // while it is set, otherwise they would overwrite the preview.
    static PREVIEW_ACTIVE: Cell<bool> = const { Cell::new(false) };
    // True while `apply_config` itself is changing the color scheme, so the
    // resulting dark-notify emission doesn't recurse back into it.
    static APPLYING: Cell<bool> = const { Cell::new(false) };
}

/// Marks the editor live preview as active/inactive. Clear it (then call
/// [`apply_config`]) when the editor closes.
pub fn set_preview_active(active: bool) {
    PREVIEW_ACTIVE.with(|p| p.set(active));
}

fn preview_active() -> bool {
    PREVIEW_ACTIVE.with(|p| p.get())
}

/// Theme id of the "system accent" mode (see `Settings.accent_color`).
pub const SYSTEM_ACCENT_ID: &str = "system-accent";

/// Fallback accent for the system-accent mode before one is picked.
pub const DEFAULT_ACCENT: &str = "#3584e4";

/// What a theme id resolves to: the app-wide color scheme plus the
/// stylesheet (if any) to layer on top.
struct Resolved {
    color_scheme: adw::ColorScheme,
    css: Option<std::borrow::Cow<'static, str>>,
}

fn scheme_for(dark: bool) -> adw::ColorScheme {
    if dark {
        adw::ColorScheme::ForceDark
    } else {
        adw::ColorScheme::ForceLight
    }
}

/// Resolves `theme_id` ("minimal", "scp-legion", a data preset id,
/// "system-accent", "custom:<id>" or `None`). An unknown/stale id resolves
/// to the system default, same as `None`.
fn resolve(
    theme_id: Option<&str>,
    custom_themes: &[crate::core::theme::CustomTheme],
    accent: Option<&str>,
) -> Resolved {
    use crate::core::theme::{builtin_palettes, generate_accent_css, generate_css};
    let system = Resolved {
        color_scheme: adw::ColorScheme::Default,
        css: None,
    };
    let Some(id) = theme_id else {
        return system;
    };
    match id {
        "scp-legion" => Resolved {
            color_scheme: adw::ColorScheme::ForceDark,
            css: Some(SCP_LEGION_CSS.into()),
        },
        "minimal" => Resolved {
            color_scheme: adw::ColorScheme::ForceDark,
            css: Some(MINIMAL_CSS.into()),
        },
        SYSTEM_ACCENT_ID => Resolved {
            color_scheme: adw::ColorScheme::Default,
            css: Some(generate_accent_css(accent.unwrap_or(DEFAULT_ACCENT)).into()),
        },
        _ => {
            if let Some(b) = builtin_palettes().iter().find(|b| b.id == id) {
                let theme = (b.palette)();
                return Resolved {
                    color_scheme: scheme_for(theme.is_dark()),
                    css: Some(generate_css(&theme).into()),
                };
            }
            id.strip_prefix("custom:")
                .and_then(|n| n.parse::<u64>().ok())
                .and_then(|n| custom_themes.iter().find(|t| t.id == n))
                .map(|theme| Resolved {
                    color_scheme: scheme_for(theme.is_dark()),
                    css: Some(generate_css(theme).into()),
                })
                .unwrap_or(system)
        }
    }
}

/// Applies the theme described by `config`: the single `theme` id, or - when
/// `theme_follow_system` is on - `theme_light`/`theme_dark` depending on the
/// system color scheme (with the scheme left unforced so it keeps following
/// the desktop). Also (re)loads `~/.config/Loom/custom.css` on top.
pub fn apply_config(config: &crate::core::config::Config) {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            APPLYING.with(|a| a.set(false));
        }
    }
    APPLYING.with(|a| a.set(true));
    let _guard = Guard;
    let s = &config.settings;
    if s.theme_follow_system {
        // Unforce first so `is_dark()` reflects the desktop, not a scheme
        // an earlier theme forced.
        let manager = adw::StyleManager::default();
        manager.set_color_scheme(adw::ColorScheme::Default);
        let id = if manager.is_dark() {
            s.theme_dark.as_deref()
        } else {
            s.theme_light.as_deref()
        };
        let mut resolved = resolve(id, &config.custom_themes, s.accent_color.as_deref());
        resolved.color_scheme = follow_scheme(resolved.color_scheme, manager.is_dark());
        install(resolved);
    } else {
        apply_theme(
            s.theme.as_deref(),
            &config.custom_themes,
            s.accent_color.as_deref(),
        );
    }
}

/// The scheme to apply in follow-system mode: normally `Default` (keep
/// following the desktop), but if the chosen theme is explicitly dark/light
/// and disagrees with the system, force the matching scheme so a dark
/// palette never renders over light libadwaita defaults.
fn follow_scheme(theme_scheme: adw::ColorScheme, system_dark: bool) -> adw::ColorScheme {
    match theme_scheme {
        adw::ColorScheme::ForceDark if !system_dark => adw::ColorScheme::ForceDark,
        adw::ColorScheme::ForceLight if system_dark => adw::ColorScheme::ForceLight,
        _ => adw::ColorScheme::Default,
    }
}

/// Applies a single `theme_id` (see [`resolve`]) to the default display,
/// plus `~/.config/Loom/custom.css` if present - always layered on top at
/// `STYLE_PROVIDER_PRIORITY_USER`. Safe to call repeatedly; always starts by
/// removing whatever the previous call added. Built-in dark/light presets
/// and custom themes force the matching `adw::ColorScheme`; `None` and
/// "system-accent" keep `ColorScheme::Default`.
pub fn apply_theme(
    theme_id: Option<&str>,
    custom_themes: &[crate::core::theme::CustomTheme],
    accent: Option<&str>,
) {
    install(resolve(theme_id, custom_themes, accent));
}

/// Applies an unsaved `theme` (editor live preview). Callers restore the
/// real theme with [`apply_config`] when the editor closes without saving.
pub fn apply_custom_theme_preview(theme: &crate::core::theme::CustomTheme) {
    set_preview_active(true);
    install(Resolved {
        color_scheme: scheme_for(theme.is_dark()),
        css: Some(crate::core::theme::generate_css(theme).into()),
    });
}

/// Always-on rules every theme relies on (drop-target outline, breadcrumb
/// emphasis). Kept in its own provider just below the theme's priority so a
/// theme or `custom.css` can still override it. Call once at startup.
pub fn install_base_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    add_provider(
        &display,
        BASE_CSS,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION - 1,
        "base",
    );
}

const BASE_CSS: &str = "
.drop-target {
  outline: 2px solid var(--accent-bg-color);
  outline-offset: -2px;
  border-radius: 6px;
}
.path-bar button.current {
  font-weight: bold;
}
.path-bar button.selected-dir {
  background: var(--accent-bg-color);
  color: var(--accent-fg-color);
  border-radius: 6px;
}
";

fn add_provider(
    display: &gtk::gdk::Display,
    css: &str,
    priority: u32,
    label: &'static str,
) -> gtk::CssProvider {
    let provider = gtk::CssProvider::new();
    provider.connect_parsing_error(move |_, section, error| {
        tracing::warn!("{label}: CSS parsing error at {section:?}: {error}");
    });
    provider.load_from_string(css);
    gtk::style_context_add_provider_for_display(display, &provider, priority);
    provider
}

fn install(resolved: Resolved) {
    adw::StyleManager::default().set_color_scheme(resolved.color_scheme);

    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };

    ACTIVE_PROVIDERS.with(|providers| {
        for provider in providers.borrow_mut().drain(..) {
            gtk::style_context_remove_provider_for_display(&display, &provider);
        }
    });

    let mut new_providers = Vec::new();
    if let Some(css) = resolved.css {
        new_providers.push(add_provider(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            "theme",
        ));
    }
    if let Some(path) = custom_css_path()
        && let Ok(css) = std::fs::read_to_string(&path)
    {
        new_providers.push(add_provider(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
            "custom.css",
        ));
    }

    ACTIVE_PROVIDERS.with(|providers| *providers.borrow_mut() = new_providers);
}

/// Connects the live-update hooks, once at startup: re-applies the current
/// config when the system light/dark preference flips (matters in
/// follow-system mode) and when `custom.css` changes on disk.
pub fn init_watchers(config: std::rc::Rc<crate::core::config::ConfigStore>) {
    {
        let config = config.clone();
        adw::StyleManager::default().connect_dark_notify(move |_| {
            if preview_active() || APPLYING.with(|a| a.get()) {
                return;
            }
            if config.snapshot().settings.theme_follow_system {
                apply_config(&config.snapshot());
            }
        });
    }
    if let Some(path) = custom_css_path() {
        let file = gtk::gio::File::for_path(path);
        match file.monitor_file(
            gtk::gio::FileMonitorFlags::NONE,
            gtk::gio::Cancellable::NONE,
        ) {
            Ok(monitor) => {
                monitor.connect_changed(move |_, _, _, _| {
                    if !preview_active() {
                        apply_config(&config.snapshot());
                    }
                });
                CSS_MONITOR.with(|m| *m.borrow_mut() = Some(monitor));
            }
            Err(e) => tracing::warn!("cannot watch custom.css: {e}"),
        }
    }
}

/// `~/.config/Loom/custom.css` - the same `ProjectDirs` triple
/// `core::config`'s `config.json` and the plugins directory use, just a
/// sibling file the user hand-edits directly rather than app-managed
/// config data, so it isn't part of `Settings`'s JSON schema.
fn custom_css_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
        .map(|dirs| dirs.config_dir().join("custom.css"))
}

/// Every selectable theme in menu order - System Default, System Accent,
/// Minimal, SCP Legion, the data presets, then `custom_themes` - as
/// `(Settings.theme value, display name)`. `None` ("System Default") is
/// always first: it's the default selection.
pub fn theme_choices(
    custom_themes: &[crate::core::theme::CustomTheme],
) -> Vec<(Option<String>, String)> {
    let mut v: Vec<(Option<String>, String)> = vec![
        (None, "System Default".to_string()),
        (
            Some(SYSTEM_ACCENT_ID.to_string()),
            "System Accent".to_string(),
        ),
        (Some("minimal".to_string()), "Minimal".to_string()),
        (Some("scp-legion".to_string()), "SCP Legion".to_string()),
    ];
    v.extend(
        crate::core::theme::builtin_palettes()
            .iter()
            .map(|b| (Some(b.id.to_string()), b.name.to_string())),
    );
    v.extend(
        custom_themes
            .iter()
            .map(|t| (Some(format!("custom:{}", t.id)), t.name.clone())),
    );
    v
}

/// The palette of whatever `theme_id` names (built-in or custom), for
/// export and duplicate. `None` for System Default / System Accent.
pub fn palette_of(
    theme_id: &str,
    custom_themes: &[crate::core::theme::CustomTheme],
) -> Option<crate::core::theme::CustomTheme> {
    if let Some(n) = theme_id.strip_prefix("custom:") {
        let n: u64 = n.parse().ok()?;
        return custom_themes.iter().find(|t| t.id == n).cloned();
    }
    crate::core::theme::palette_for_id(theme_id)
}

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
            scheme: crate::core::theme::ThemeScheme::Auto,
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
            let accent = crate::core::theme::generate_accent_css("#3584e4");
            let mut sheets: Vec<(String, String)> = vec![
                ("scp-legion.css".into(), SCP_LEGION_CSS.into()),
                ("minimal.css".into(), MINIMAL_CSS.into()),
                ("generated custom theme".into(), generated),
                ("system accent".into(), accent),
                ("base".into(), BASE_CSS.into()),
            ];
            for b in crate::core::theme::builtin_palettes() {
                sheets.push((
                    format!("preset {}", b.id),
                    crate::core::theme::generate_css(&(b.palette)()),
                ));
            }
            for (name, css) in sheets.iter().map(|(n, c)| (n.as_str(), c.as_str())) {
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
