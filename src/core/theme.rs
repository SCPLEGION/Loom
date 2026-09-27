use serde::{Deserialize, Serialize};

/// A user-created GTK theme: nine base colors plus corner radius and
/// monospace toggle, expanded into full GTK4 CSS by [`generate_css`]. Mirrors
/// the selector coverage of the hand-authored presets in `data/themes/`
/// (`scp-legion.css`, `minimal.css`), but derives edge/tint variants via
/// `alpha()` instead of requiring a hand-tuned shade per selector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomTheme {
    pub id: u64,
    pub name: String,
    /// Canvas background, hex like "#09090B".
    pub bg: String,
    /// Headerbar/sidebar/panel chrome background.
    pub bg_alt: String,
    /// Input fields / hover background.
    pub surface: String,
    /// Default border color.
    pub border: String,
    /// Primary text.
    pub fg: String,
    /// Secondary/muted text.
    pub fg_muted: String,
    /// Primary action / selection / focus color.
    pub accent: String,
    /// Caution color.
    pub warning: String,
    /// Danger/delete color.
    pub destructive: String,
    /// 0-20, applied to buttons/entries/dropdown/popover/toast/tooltip/scrollbar-slider.
    pub corner_radius: u8,
    /// If true, forces a monospace font stack across the whole UI.
    pub monospace: bool,
}

/// Parses a `"#rgb"`/`"#rrggbb"` hex color (leading `#` optional) into 8-bit
/// RGB components. Returns `None` for anything else - a CSS keyword,
/// `rgb(...)`, malformed input - so callers can fall back gracefully
/// instead of panicking; a user-supplied theme color is not guaranteed to
/// be hex (the color picker always emits hex today, but this also guards
/// against a hand-edited `custom.css`-style value making it in later).
fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b))
        }
        3 => {
            let nibble = |c: char| u8::from_str_radix(&c.to_string(), 16).ok().map(|n| n * 17);
            let mut chars = hex.chars();
            let r = nibble(chars.next()?)?;
            let g = nibble(chars.next()?)?;
            let b = nibble(chars.next()?)?;
            Some((r, g, b))
        }
        _ => None,
    }
}

/// WCAG relative luminance (0.0 black .. 1.0 white) of an sRGB color - the
/// standard linearize-then-weight formula every WCAG contrast-ratio
/// calculation is built on.
fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let channel = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// The luminance above which black text contrasts better than white text
/// against a given background - the crossover point where
/// `(L+0.05)/0.05 == 1.05/(L+0.05)`, i.e. `L == sqrt(1.05*0.05) - 0.05`.
const CONTRAST_LUMINANCE_THRESHOLD: f64 = 0.179;

/// The luminance below which a background reads as "dark" for the purpose
/// of picking a whole `adw::ColorScheme` (`ui::theme::apply_theme`) - a
/// coarser, perceptual "is this a dark theme" question, not the precise
/// text-contrast crossover above, so it uses plain mid-gray (sRGB 0.5)
/// rather than [`CONTRAST_LUMINANCE_THRESHOLD`].
const DARK_BACKGROUND_LUMINANCE_THRESHOLD: f64 = 0.5;

/// Whether `bg_hex` (a [`CustomTheme::bg`]) reads as a dark background -
/// used by `ui::theme::apply_theme` to decide whether a custom theme should
/// force `ColorScheme::ForceDark` or `ColorScheme::ForceLight`. Unparseable
/// input is treated as dark, matching this generator's own dark-by-default
/// sample/preset palettes.
pub fn is_dark_background(bg_hex: &str) -> bool {
    parse_hex_color(bg_hex)
        .map(|rgb| relative_luminance(rgb) <= DARK_BACKGROUND_LUMINANCE_THRESHOLD)
        .unwrap_or(true)
}

/// Picks a readable foreground for text/icons drawn on top of `bg_hex`:
/// `on_light_bg` (expected dark) when `bg_hex` is bright enough that dark
/// text reads better, `on_dark_bg` (expected light) otherwise. Both
/// fallback options are colors already in the caller's own palette (e.g.
/// the theme's `bg`/`fg`) rather than hardcoded black/white, so the result
/// stays visually consistent with the rest of the generated theme. Falls
/// back to `on_dark_bg` - the historical default - when `bg_hex` isn't
/// parseable hex.
fn contrasting_fg(bg_hex: &str, on_dark_bg: &str, on_light_bg: &str) -> String {
    let needs_dark_text = parse_hex_color(bg_hex)
        .map(|rgb| relative_luminance(rgb) > CONTRAST_LUMINANCE_THRESHOLD)
        .unwrap_or(false);
    if needs_dark_text {
        on_light_bg.to_string()
    } else {
        on_dark_bg.to_string()
    }
}

/// Renders `theme` into a full GTK4 CSS stylesheet as plain text.
pub fn generate_css(theme: &CustomTheme) -> String {
    let CustomTheme {
        bg,
        bg_alt,
        surface,
        border,
        fg,
        fg_muted,
        accent,
        warning,
        destructive,
        corner_radius,
        monospace,
        ..
    } = theme;
    let radius = corner_radius;
    // libadwaita's own window-corner radius, capped independently of the
    // control radius above: a 20px control radius would otherwise blow up
    // the whole window's corners far past anything Adwaita itself allows.
    let window_radius = (*corner_radius).min(12);

    // `accent`/`destructive`/`warning` all double as their own "-bg-color"
    // (a solid fill, e.g. for a suggested-action button), so their "-fg-color"
    // needs to contrast against *that* color, not against the window
    // background - picked automatically instead of hardcoding "light text"
    // (which looks fine on a dark accent but unreadable on a bright one,
    // e.g. this generator's own default green accent, #4ADE80).
    let accent_fg = contrasting_fg(accent, fg, bg);
    let destructive_fg = contrasting_fg(destructive, fg, bg);
    let warning_fg = contrasting_fg(warning, fg, bg);
    // Adwaita's own shade strengths: much heavier on dark backgrounds, where
    // a light-theme shadow would be invisible, and vice versa.
    let (shade, strong_shade) = if is_dark_background(bg) {
        ("rgba(0, 0, 0, 0.36)", "rgba(0, 0, 0, 0.5)")
    } else {
        ("rgba(0, 0, 0, 0.07)", "rgba(0, 0, 0, 0.12)")
    };

    let font_rule = if *monospace {
        "* {\n  font-family: \"JetBrains Mono\", \"Courier New\", monospace;\n}\n\n"
    } else {
        ""
    };

    format!(
        "@define-color bg          {bg};\n\
@define-color bg_alt      {bg_alt};\n\
@define-color surface     {surface};\n\
@define-color border      {border};\n\
@define-color fg          {fg};\n\
@define-color fg_muted    {fg_muted};\n\
@define-color accent      {accent};\n\
@define-color warning     {warning};\n\
@define-color destructive {destructive};\n\
\n\
/* libadwaita 1.6+ CSS variables - this is what actually recolors the\n\
   built-in widgets (popovers, cards, dialogs, sidebars, toasts,\n\
   preferences pages, the secondary sidebar, ...), not just the handful of\n\
   selectors given explicit rules below. accent/destructive/warning \"-fg\"\n\
   colors are picked automatically above from the relative luminance of\n\
   their matching \"-bg\" color, so light-on-light / dark-on-dark never\n\
   happens no matter what the user picks in the color dialog. */\n\
:root {{\n\
  --accent-color: {accent};\n\
  --accent-bg-color: {accent};\n\
  --accent-fg-color: {accent_fg};\n\
  --destructive-color: {destructive};\n\
  --destructive-bg-color: {destructive};\n\
  --destructive-fg-color: {destructive_fg};\n\
  --success-color: {accent};\n\
  --success-bg-color: {accent};\n\
  --success-fg-color: {accent_fg};\n\
  --warning-color: {warning};\n\
  --warning-bg-color: {warning};\n\
  --warning-fg-color: {warning_fg};\n\
  --error-color: {destructive};\n\
  --error-bg-color: {destructive};\n\
  --error-fg-color: {destructive_fg};\n\
\n\
  --window-bg-color: {bg};\n\
  --window-fg-color: {fg};\n\
  --window-radius: {window_radius}px;\n\
  --border-color: {border};\n\
\n\
  --view-bg-color: {bg};\n\
  --view-fg-color: {fg};\n\
\n\
  --headerbar-bg-color: {bg_alt};\n\
  --headerbar-fg-color: {fg};\n\
  --headerbar-border-color: {border};\n\
  --headerbar-backdrop-color: {bg_alt};\n\
  --headerbar-shade-color: {shade};\n\
  --headerbar-darker-shade-color: {strong_shade};\n\
\n\
  --sidebar-bg-color: {bg_alt};\n\
  --sidebar-fg-color: {fg};\n\
  --sidebar-backdrop-color: {bg_alt};\n\
  --sidebar-border-color: {border};\n\
  --sidebar-shade-color: {shade};\n\
\n\
  --secondary-sidebar-bg-color: {bg_alt};\n\
  --secondary-sidebar-fg-color: {fg};\n\
  --secondary-sidebar-backdrop-color: {bg_alt};\n\
  --secondary-sidebar-border-color: {border};\n\
  --secondary-sidebar-shade-color: {shade};\n\
\n\
  --card-bg-color: {surface};\n\
  --card-fg-color: {fg};\n\
  --card-shade-color: {shade};\n\
\n\
  --dialog-bg-color: {bg_alt};\n\
  --dialog-fg-color: {fg};\n\
\n\
  --popover-bg-color: {surface};\n\
  --popover-fg-color: {fg};\n\
  --popover-shade-color: {shade};\n\
\n\
  --overview-bg-color: {bg_alt};\n\
  --overview-fg-color: {fg};\n\
\n\
  --thumbnail-bg-color: {surface};\n\
  --thumbnail-fg-color: {fg};\n\
\n\
  --shade-color: {shade};\n\
  --scrollbar-outline-color: {strong_shade};\n\
}}\n\
\n\
{font_rule}\
headerbar {{\n\
  box-shadow: none;\n\
}}\n\
\n\
button:not(.flat):not(.circular):not(.image-button):not(.osd) {{\n\
  background-color: transparent;\n\
  color: @fg;\n\
  border: 1px solid @border;\n\
  border-radius: {radius}px;\n\
  transition: background-color 100ms ease, border-color 100ms ease, color 100ms ease;\n\
}}\n\
button:not(.flat):not(.circular):not(.image-button):not(.osd):hover {{\n\
  background-color: @surface;\n\
  border-color: @accent;\n\
}}\n\
button:not(.flat):not(.circular):not(.image-button):not(.osd):active,\n\
button:not(.flat):not(.circular):not(.image-button):not(.osd):checked {{\n\
  background-color: @surface;\n\
}}\n\
button.suggested-action:not(.flat):not(.circular):not(.image-button):not(.osd) {{\n\
  background-color: alpha(@accent, 0.15);\n\
  border-color: alpha(@accent, 0.4);\n\
  color: @accent;\n\
}}\n\
button.suggested-action:not(.flat):not(.circular):not(.image-button):not(.osd):hover {{\n\
  background-color: alpha(@accent, 0.25);\n\
  border-color: @accent;\n\
}}\n\
button.destructive-action:not(.flat):not(.circular):not(.image-button):not(.osd) {{\n\
  border-color: alpha(@destructive, 0.4);\n\
  color: @destructive;\n\
}}\n\
button.destructive-action:not(.flat):not(.circular):not(.image-button):not(.osd):hover {{\n\
  border-color: @destructive;\n\
}}\n\
button.flat:hover {{\n\
  border-color: @border;\n\
}}\n\
\n\
entry,\n\
spinbutton,\n\
dropdown,\n\
dropdown > button {{\n\
  background-color: @surface;\n\
  color: @fg;\n\
  border: 1px solid @border;\n\
  border-radius: {radius}px;\n\
  caret-color: @accent;\n\
  box-shadow: none;\n\
}}\n\
entry:focus-within,\n\
dropdown:focus-within {{\n\
  border-color: @accent;\n\
}}\n\
entry placeholdertext {{\n\
  color: @fg_muted;\n\
}}\n\
entry.error {{\n\
  border-color: @destructive;\n\
}}\n\
entry.warning {{\n\
  border-color: @warning;\n\
}}\n\
\n\
checkbutton check,\n\
radiobutton radio {{\n\
  background-color: @surface;\n\
  border: 1px solid @border;\n\
}}\n\
checkbutton check:checked,\n\
radiobutton radio:checked {{\n\
  background-color: @accent;\n\
  border-color: @accent;\n\
  color: @bg;\n\
}}\n\
\n\
switch {{\n\
  background-color: @surface;\n\
  border: 1px solid @border;\n\
}}\n\
switch:checked {{\n\
  background-color: @accent;\n\
  border-color: @accent;\n\
}}\n\
switch slider {{\n\
  background-color: @fg_muted;\n\
}}\n\
switch:checked slider {{\n\
  background-color: @bg;\n\
}}\n\
\n\
columnview,\n\
columnview.view,\n\
listview {{\n\
  background-color: @bg;\n\
  color: @fg;\n\
}}\n\
columnview > header,\n\
columnview header {{\n\
  background-color: @bg_alt;\n\
  border-bottom: 1px solid @border;\n\
  color: @fg_muted;\n\
}}\n\
columnview row,\n\
listview row {{\n\
  transition: background-color 100ms ease;\n\
}}\n\
columnview row:hover,\n\
listview row:hover {{\n\
  background-color: @surface;\n\
}}\n\
columnview row:selected,\n\
listview row:selected {{\n\
  background-color: alpha(@accent, 0.15);\n\
  color: @fg;\n\
}}\n\
\n\
.sidebar,\n\
.navigation-sidebar {{\n\
  border-right: 1px solid @border;\n\
}}\n\
\n\
toast {{\n\
  background-color: @bg_alt;\n\
  border: 1px solid @border;\n\
  border-radius: {radius}px;\n\
  box-shadow: none;\n\
}}\n\
\n\
tooltip {{\n\
  background-color: @bg_alt;\n\
  border: 1px solid @border;\n\
  border-radius: {radius}px;\n\
  color: @fg;\n\
}}\n\
\n\
scrollbar slider {{\n\
  background-color: @border;\n\
  border-radius: {radius}px;\n\
}}\n\
scrollbar slider:hover {{\n\
  background-color: @fg_muted;\n\
}}\n\
\n\
menu,\n\
popover.menu contents,\n\
popover contents {{\n\
  border: 1px solid @border;\n\
  border-radius: {radius}px;\n\
  box-shadow: none;\n\
}}\n\
\n\
progressbar > trough {{\n\
  background-color: @surface;\n\
  border: 1px solid @border;\n\
}}\n\
progressbar > trough > progress {{\n\
  background-color: @accent;\n\
}}\n\
\n\
separator {{\n\
  background-color: @border;\n\
}}\n\
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> CustomTheme {
        CustomTheme {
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

    #[test]
    fn includes_all_base_colors() {
        let theme = sample();
        let css = generate_css(&theme);
        assert!(css.contains("#09090B"));
        assert!(css.contains("#111114"));
        assert!(css.contains("#18181C"));
        assert!(css.contains("#2A2A2F"));
        assert!(css.contains("#E4E4E7"));
        assert!(css.contains("#71717A"));
        assert!(css.contains("#4ADE80"));
        assert!(css.contains("#FACC15"));
        assert!(css.contains("#EF4444"));
    }

    #[test]
    fn applies_corner_radius_uniformly() {
        let mut theme = sample();
        theme.corner_radius = 12;
        let css = generate_css(&theme);
        assert!(css.contains("border-radius: 12px;"));
        assert!(!css.contains("border-radius: 8px;"));
    }

    #[test]
    fn zero_corner_radius_is_sharp() {
        let mut theme = sample();
        theme.corner_radius = 0;
        let css = generate_css(&theme);
        assert!(css.contains("border-radius: 0px;"));
    }

    #[test]
    fn monospace_true_emits_font_rule() {
        let mut theme = sample();
        theme.monospace = true;
        let css = generate_css(&theme);
        assert!(css.contains("font-family: \"JetBrains Mono\", \"Courier New\", monospace;"));
    }

    #[test]
    fn monospace_false_omits_font_rule() {
        let theme = sample();
        let css = generate_css(&theme);
        assert!(!css.contains("font-family"));
    }

    #[test]
    fn covers_expected_selectors() {
        let theme = sample();
        let css = generate_css(&theme);
        for selector in [
            "headerbar {",
            "button:not(.flat):not(.circular):not(.image-button):not(.osd) {",
            "entry,",
            "checkbutton check,",
            "switch {",
            "columnview > header,",
            "columnview row:selected,",
            ".sidebar,",
            "toast {",
            "tooltip {",
            "scrollbar slider {",
            "popover contents {",
            "progressbar > trough {",
            "separator {",
            ":root {",
        ] {
            assert!(css.contains(selector), "missing selector: {selector}");
        }
    }

    #[test]
    fn uses_alpha_for_tinted_states() {
        let theme = sample();
        let css = generate_css(&theme);
        assert!(css.contains("alpha(@accent, 0.15)"));
        assert!(css.contains("alpha(@destructive, 0.4)"));
    }

    #[test]
    fn emits_libadwaita_variables() {
        let theme = sample();
        let css = generate_css(&theme);
        for var in [
            "--accent-bg-color:",
            "--accent-fg-color:",
            "--destructive-bg-color:",
            "--destructive-fg-color:",
            "--warning-bg-color:",
            "--warning-fg-color:",
            "--success-bg-color:",
            "--error-bg-color:",
            "--window-bg-color:",
            "--window-radius:",
            "--view-bg-color:",
            "--headerbar-bg-color:",
            "--headerbar-border-color:",
            "--headerbar-backdrop-color:",
            "--sidebar-bg-color:",
            "--sidebar-border-color:",
            "--sidebar-shade-color:",
            "--secondary-sidebar-bg-color:",
            "--card-bg-color:",
            "--dialog-bg-color:",
            "--popover-bg-color:",
            "--overview-bg-color:",
            "--thumbnail-bg-color:",
            "--shade-color:",
            "--scrollbar-outline-color:",
        ] {
            assert!(css.contains(var), "missing libadwaita variable: {var}");
        }
        // No stale legacy `@define-color xxx_bg_color` remap left behind -
        // the `:root` block above is the only thing recoloring libadwaita's
        // own widgets now.
        assert!(!css.contains("@define-color window_bg_color"));
        assert!(!css.contains("@define-color accent_fg_color"));
    }

    #[test]
    fn window_radius_caps_at_twelve_px() {
        let mut theme = sample();
        theme.corner_radius = 20;
        let css = generate_css(&theme);
        assert!(css.contains("--window-radius: 12px;"));
    }

    #[test]
    fn parse_hex_color_accepts_shorthand_and_rejects_garbage() {
        assert_eq!(parse_hex_color("#fff"), Some((255, 255, 255)));
        assert_eq!(parse_hex_color("000"), Some((0, 0, 0)));
        assert_eq!(parse_hex_color("#4ADE80"), Some((0x4A, 0xDE, 0x80)));
        assert_eq!(parse_hex_color("not-a-color"), None);
        assert_eq!(parse_hex_color("rgb(0,0,0)"), None);
    }

    #[test]
    fn relative_luminance_orders_black_gray_white() {
        let black = relative_luminance((0, 0, 0));
        let gray = relative_luminance((128, 128, 128));
        let white = relative_luminance((255, 255, 255));
        assert!(black < gray);
        assert!(gray < white);
        assert!((white - 1.0).abs() < 1e-9);
        assert_eq!(black, 0.0);
    }

    #[test]
    fn contrasting_fg_picks_dark_text_on_bright_accent() {
        // The bug this whole helper exists to fix: a bright green accent
        // (this generator's own default, #4ADE80) previously always got
        // the theme's light `fg` as its "-fg-color", which is nearly
        // unreadable on top of it.
        let fg = contrasting_fg("#4ADE80", "#E4E4E7", "#09090B");
        assert_eq!(fg, "#09090B");
    }

    #[test]
    fn contrasting_fg_picks_light_text_on_dark_bg() {
        let fg = contrasting_fg("#0A1F14", "#E4E4E7", "#09090B");
        assert_eq!(fg, "#E4E4E7");
    }

    #[test]
    fn contrasting_fg_falls_back_on_dark_bg_value_for_non_hex() {
        let fg = contrasting_fg("not-a-color", "#E4E4E7", "#09090B");
        assert_eq!(fg, "#E4E4E7");
    }

    #[test]
    fn is_dark_background_classifies_dark_and_light_bg() {
        assert!(is_dark_background("#09090B"));
        assert!(is_dark_background("#1E1E1E"));
        assert!(!is_dark_background("#FAFAFB"));
        assert!(!is_dark_background("#FFFFFF"));
        // Unparseable input defaults to dark - matches this generator's
        // own presets, all of which are dark by default.
        assert!(is_dark_background("not-a-color"));
    }

    #[test]
    fn accent_and_destructive_fg_contrast_with_their_own_bg() {
        // Both `--accent-fg-color` and `--accent-bg-color` are set to the
        // theme's bright green accent, and `--destructive-fg-color` /
        // `--destructive-bg-color` to its red - each "-fg" must therefore
        // resolve to the theme's dark `bg`, not its light `fg`, for both.
        let theme = sample();
        let css = generate_css(&theme);
        assert!(css.contains("--accent-fg-color: #09090B;"));
        assert!(css.contains("--destructive-fg-color: #09090B;"));
    }
}
