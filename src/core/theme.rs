use serde::{Deserialize, Serialize};

/// Whether a theme is a light or a dark one, i.e. which `adw::ColorScheme`
/// it should be shown under. `Auto` (the default, and what every theme
/// saved before this field existed deserializes to) derives it from the
/// luminance of [`CustomTheme::bg`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeScheme {
    #[default]
    Auto,
    Light,
    Dark,
}

/// A user-created GTK theme: nine base colors plus corner radius and
/// monospace toggle, expanded into full GTK4 CSS by [`generate_css`]. Mirrors
/// the selector coverage of the hand-authored presets in `data/themes/`
/// (`scp-legion.css`, `minimal.css`), but derives edge/tint variants via
/// `alpha()` instead of requiring a hand-tuned shade per selector. The
/// data-driven built-in presets ([`builtin_palettes`]) are `CustomTheme`s too.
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
    /// Light/dark classification; `Auto` = luminance of `bg`.
    #[serde(default)]
    pub scheme: ThemeScheme,
}

/// Largest accepted `corner_radius`.
pub const MAX_CORNER_RADIUS: u8 = 20;

/// Parses a `"#rgb"`/`"#rrggbb"` hex color (leading `#` optional) into 8-bit
/// RGB components. Returns `None` for anything else - a CSS keyword,
/// `rgb(...)`, malformed or non-ASCII input - so callers can fall back
/// gracefully instead of panicking.
pub fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    // ASCII hex digits only: guards the byte slicing below against
    // multi-byte characters and rejects `from_str_radix`'s "+f" quirk.
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b))
        }
        3 => {
            let nibble = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|n| n * 17);
            Some((nibble(0)?, nibble(1)?, nibble(2)?))
        }
        _ => None,
    }
}

/// Returns `hex` as a CSS-safe `"#..."` string (keeping its digits and case)
/// if it is a valid color, else `None`.
fn normalize_hex(hex: &str) -> Option<String> {
    parse_hex_color(hex)?;
    Some(format!("#{}", hex.strip_prefix('#').unwrap_or(hex)))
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

/// WCAG contrast ratio (1.0 ..= 21.0) between two hex colors, or `None` if
/// either is unparseable.
pub fn contrast_ratio(a: &str, b: &str) -> Option<f64> {
    let la = relative_luminance(parse_hex_color(a)?);
    let lb = relative_luminance(parse_hex_color(b)?);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    Some((hi + 0.05) / (lo + 0.05))
}

/// The luminance below which a background reads as "dark" for the purpose
/// of picking a whole `adw::ColorScheme` (`ui::theme::apply_theme`) - a
/// coarser, perceptual "is this a dark theme" question, so it uses plain
/// mid-gray (sRGB 0.5) rather than a text-contrast crossover.
const DARK_BACKGROUND_LUMINANCE_THRESHOLD: f64 = 0.5;

/// Whether `bg_hex` (a [`CustomTheme::bg`]) reads as a dark background.
/// Unparseable input is treated as dark, matching the dark-by-default
/// sample/preset palettes.
pub fn is_dark_background(bg_hex: &str) -> bool {
    parse_hex_color(bg_hex)
        .map(|rgb| relative_luminance(rgb) <= DARK_BACKGROUND_LUMINANCE_THRESHOLD)
        .unwrap_or(true)
}

/// Picks whichever of `a` / `b` has the higher WCAG contrast ratio against
/// `color_hex` - for text/icons drawn on a solid accent/destructive/warning
/// fill. Doesn't assume which of the two is the light one, so it works for
/// light and dark themes alike. Falls back to `a` when `color_hex` (or both
/// candidates) can't be parsed.
pub fn contrasting_fg(color_hex: &str, a: &str, b: &str) -> String {
    let ca = contrast_ratio(color_hex, a);
    let cb = contrast_ratio(color_hex, b);
    match (ca, cb) {
        (Some(x), Some(y)) if y > x => b.to_string(),
        (None, Some(_)) => b.to_string(),
        _ => a.to_string(),
    }
}

/// Black or white, whichever reads better on `color_hex` - used by the
/// system-accent mode, which has no palette of its own to pick from.
fn black_or_white_on(color_hex: &str) -> &'static str {
    match contrast_ratio(color_hex, "#ffffff") {
        Some(white) if white >= 4.5 => "#ffffff",
        Some(_) => "#000000",
        None => "#ffffff",
    }
}

impl CustomTheme {
    /// Whether this theme should be presented as dark.
    pub fn is_dark(&self) -> bool {
        match self.scheme {
            ThemeScheme::Dark => true,
            ThemeScheme::Light => false,
            ThemeScheme::Auto => is_dark_background(&self.bg),
        }
    }

    /// A copy that is safe to paste into CSS: every color that isn't valid
    /// hex falls back to the SCP Legion value for that slot (valid ones are
    /// normalized to a leading `#`), and `corner_radius` is capped.
    pub fn sanitized(&self) -> CustomTheme {
        let fallback = scp_legion_palette();
        let fix = |value: &str, default: &str| {
            normalize_hex(value).unwrap_or_else(|| default.to_string())
        };
        CustomTheme {
            id: self.id,
            name: self.name.clone(),
            bg: fix(&self.bg, &fallback.bg),
            bg_alt: fix(&self.bg_alt, &fallback.bg_alt),
            surface: fix(&self.surface, &fallback.surface),
            border: fix(&self.border, &fallback.border),
            fg: fix(&self.fg, &fallback.fg),
            fg_muted: fix(&self.fg_muted, &fallback.fg_muted),
            accent: fix(&self.accent, &fallback.accent),
            warning: fix(&self.warning, &fallback.warning),
            destructive: fix(&self.destructive, &fallback.destructive),
            corner_radius: self.corner_radius.min(MAX_CORNER_RADIUS),
            monospace: self.monospace,
            scheme: self.scheme,
        }
    }

    /// `(field name, value)` of every color slot, for validation messages.
    fn color_fields(&self) -> [(&'static str, &str); 9] {
        [
            ("bg", &self.bg),
            ("bg_alt", &self.bg_alt),
            ("surface", &self.surface),
            ("border", &self.border),
            ("fg", &self.fg),
            ("fg_muted", &self.fg_muted),
            ("accent", &self.accent),
            ("warning", &self.warning),
            ("destructive", &self.destructive),
        ]
    }
}

fn palette(
    name: &str,
    scheme: ThemeScheme,
    colors: [&str; 9],
    corner_radius: u8,
    monospace: bool,
) -> CustomTheme {
    let [
        bg,
        bg_alt,
        surface,
        border,
        fg,
        fg_muted,
        accent,
        warning,
        destructive,
    ] = colors.map(str::to_string);
    CustomTheme {
        id: 0,
        name: name.to_string(),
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
        scheme,
    }
}

/// The SCP Legion palette (matches `data/themes/scp-legion.css`). Also the
/// fallback for invalid colors and the starting point of a new theme.
pub fn scp_legion_palette() -> CustomTheme {
    palette(
        "SCP Legion",
        ThemeScheme::Dark,
        [
            "#09090B", "#0D0D10", "#111114", "#2A2A2F", "#E4E4E7", "#52525B", "#4ADE80", "#FACC15",
            "#EF4444",
        ],
        0,
        true,
    )
}

/// The Minimal palette (matches `data/themes/minimal.css`).
pub fn minimal_palette() -> CustomTheme {
    palette(
        "Minimal",
        ThemeScheme::Dark,
        [
            "#1E1E1E", "#1A1A1A", "#242424", "#2C2C2C", "#E0E0E0", "#6E6E6E", "#8A8A8A", "#D8A657",
            "#C4635C",
        ],
        6,
        false,
    )
}

/// A built-in preset that is pure data, rendered through [`generate_css`].
pub struct BuiltinTheme {
    pub id: &'static str,
    pub name: &'static str,
    pub palette: fn() -> CustomTheme,
}

macro_rules! preset {
    ($fn:ident, $name:expr, $scheme:expr, $colors:expr, $radius:expr) => {
        fn $fn() -> CustomTheme {
            palette($name, $scheme, $colors, $radius, false)
        }
    };
}

preset!(
    paper_palette,
    "Paper",
    ThemeScheme::Light,
    [
        "#FAFAF8", "#F0EFEB", "#FFFFFF", "#D8D6CF", "#26251F", "#6B6960", "#2F6F4F", "#8A5A00",
        "#C62828"
    ],
    8
);
preset!(
    nord_palette,
    "Nord",
    ThemeScheme::Dark,
    [
        "#2E3440", "#3B4252", "#434C5E", "#4C566A", "#ECEFF4", "#A3AEC2", "#88C0D0", "#EBCB8B",
        "#BF616A"
    ],
    6
);
preset!(
    gruvbox_dark_palette,
    "Gruvbox Dark",
    ThemeScheme::Dark,
    [
        "#282828", "#1D2021", "#3C3836", "#504945", "#EBDBB2", "#A89984", "#B8BB26", "#FABD2F",
        "#FB4934"
    ],
    4
);
preset!(
    catppuccin_mocha_palette,
    "Catppuccin Mocha",
    ThemeScheme::Dark,
    [
        "#1E1E2E", "#181825", "#313244", "#45475A", "#CDD6F4", "#A6ADC8", "#CBA6F7", "#F9E2AF",
        "#F38BA8"
    ],
    8
);
preset!(
    catppuccin_latte_palette,
    "Catppuccin Latte",
    ThemeScheme::Light,
    [
        "#EFF1F5", "#E6E9EF", "#DCE0E8", "#BCC0CC", "#4C4F69", "#6C6F85", "#8839EF", "#DF8E1D",
        "#D20F39"
    ],
    8
);
preset!(
    dracula_palette,
    "Dracula",
    ThemeScheme::Dark,
    [
        "#282A36", "#21222C", "#343746", "#44475A", "#F8F8F2", "#8A94BF", "#BD93F9", "#FFB86C",
        "#FF5555"
    ],
    6
);
preset!(
    solarized_dark_palette,
    "Solarized Dark",
    ThemeScheme::Dark,
    [
        "#002B36", "#073642", "#0B3E4B", "#586E75", "#93A1A1", "#7A8F94", "#2AA198", "#B58900",
        "#DC322F"
    ],
    4
);
preset!(
    solarized_light_palette,
    "Solarized Light",
    ThemeScheme::Light,
    [
        "#FDF6E3", "#EEE8D5", "#FFFBF0", "#D3CBB7", "#586E75", "#7A8F94", "#1E6AA0", "#966F00",
        "#DC322F"
    ],
    4
);
preset!(
    high_contrast_palette,
    "High Contrast Dark",
    ThemeScheme::Dark,
    [
        "#000000", "#0A0A0A", "#1A1A1A", "#FFFFFF", "#FFFFFF", "#E0E0E0", "#FFD700", "#FFB000",
        "#FF6B6B"
    ],
    2
);

static BUILTINS: [BuiltinTheme; 9] = [
    BuiltinTheme {
        id: "paper",
        name: "Paper",
        palette: paper_palette,
    },
    BuiltinTheme {
        id: "nord",
        name: "Nord",
        palette: nord_palette,
    },
    BuiltinTheme {
        id: "gruvbox-dark",
        name: "Gruvbox Dark",
        palette: gruvbox_dark_palette,
    },
    BuiltinTheme {
        id: "catppuccin-mocha",
        name: "Catppuccin Mocha",
        palette: catppuccin_mocha_palette,
    },
    BuiltinTheme {
        id: "catppuccin-latte",
        name: "Catppuccin Latte",
        palette: catppuccin_latte_palette,
    },
    BuiltinTheme {
        id: "dracula",
        name: "Dracula",
        palette: dracula_palette,
    },
    BuiltinTheme {
        id: "solarized-dark",
        name: "Solarized Dark",
        palette: solarized_dark_palette,
    },
    BuiltinTheme {
        id: "solarized-light",
        name: "Solarized Light",
        palette: solarized_light_palette,
    },
    BuiltinTheme {
        id: "high-contrast",
        name: "High Contrast Dark",
        palette: high_contrast_palette,
    },
];

/// The data-driven built-in presets, in menu order.
pub fn builtin_palettes() -> &'static [BuiltinTheme] {
    &BUILTINS
}

/// The palette behind any built-in theme id: the data presets plus the
/// hand-written "minimal" and "scp-legion" (whose CSS stays hand-authored,
/// but whose colors are mirrored here for duplicate/export/fill).
pub fn palette_for_id(id: &str) -> Option<CustomTheme> {
    match id {
        "minimal" => Some(minimal_palette()),
        "scp-legion" => Some(scp_legion_palette()),
        _ => BUILTINS.iter().find(|b| b.id == id).map(|b| (b.palette)()),
    }
}

/// Serializes `theme` as pretty JSON for export.
pub fn theme_to_json(theme: &CustomTheme) -> String {
    serde_json::to_string_pretty(theme).unwrap_or_else(|_| "{}".to_string())
}

/// Parses an exported theme. Every color must be valid hex (the error names
/// each bad field); colors are normalized and the radius capped. The
/// returned theme has `id` 0 - the caller assigns a fresh one.
pub fn theme_from_json(json: &str) -> Result<CustomTheme, String> {
    let theme: CustomTheme =
        serde_json::from_str(json).map_err(|e| format!("Not a valid theme file: {e}"))?;
    let bad: Vec<&str> = theme
        .color_fields()
        .iter()
        .filter(|(_, v)| parse_hex_color(v).is_none())
        .map(|(k, _)| *k)
        .collect();
    if !bad.is_empty() {
        return Err(format!("Invalid color in: {}", bad.join(", ")));
    }
    let mut theme = theme.sanitized();
    if theme.name.trim().is_empty() {
        theme.name = "Imported Theme".to_string();
    }
    theme.id = 0;
    Ok(theme)
}

/// Minimal stylesheet for the "system accent" mode: only the three accent
/// variables, everything else stays the system theme's.
pub fn generate_accent_css(accent_hex: &str) -> String {
    let accent = normalize_hex(accent_hex).unwrap_or_else(|| "#3584e4".to_string());
    let fg = black_or_white_on(&accent);
    format!(
        ":root {{\n  --accent-bg-color: {accent};\n  --accent-fg-color: {fg};\n  --accent-color: {accent};\n}}\n"
    )
}

/// Renders `theme` into a full GTK4 CSS stylesheet as plain text.
pub fn generate_css(theme: &CustomTheme) -> String {
    let theme = &theme.sanitized();
    let dark = theme.is_dark();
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
    let (shade, strong_shade) = if dark {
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
@define-color accent_fg   {accent_fg};\n\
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
  color: @accent_fg;\n\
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
  background-color: @accent_fg;\n\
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
            scheme: ThemeScheme::Auto,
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

    #[test]
    fn parse_hex_color_non_ascii_does_not_panic() {
        // 6 bytes, but not 6 ASCII chars: byte slicing would split a char.
        assert_eq!(parse_hex_color("é€é"), None);
        assert_eq!(parse_hex_color("#ééé"), None);
        assert_eq!(parse_hex_color("+f+f+f"), None);
    }

    #[test]
    fn sanitized_replaces_bad_colors_and_caps_radius() {
        let mut t = sample();
        t.bg = "red; } body { display:none".to_string();
        t.accent = "é€é".to_string();
        t.corner_radius = 200;
        let s = t.sanitized();
        assert_eq!(s.bg, scp_legion_palette().bg);
        assert_eq!(s.accent, scp_legion_palette().accent);
        assert_eq!(s.corner_radius, 20);
        let css = generate_css(&t);
        assert!(!css.contains("display:none"));
    }

    #[test]
    fn builtin_palettes_are_valid_and_readable() {
        assert_eq!(builtin_palettes().len(), 9);
        for b in builtin_palettes() {
            let t = (b.palette)();
            for (field, value) in t.color_fields() {
                assert!(parse_hex_color(value).is_some(), "{}: bad {field}", b.id);
            }
            let accent_fg = contrasting_fg(&t.accent, &t.fg, &t.bg);
            let r = contrast_ratio(&t.accent, &accent_fg).unwrap();
            assert!(r >= 4.5, "{}: accent-fg contrast {r:.2}", b.id);
            let r = contrast_ratio(&t.fg, &t.bg).unwrap();
            assert!(r >= 4.5, "{}: fg/bg contrast {r:.2}", b.id);
            assert_ne!(t.scheme, ThemeScheme::Auto, "{}", b.id);
        }
        let hc = high_contrast_palette();
        assert!(contrast_ratio(&hc.fg_muted, &hc.bg).unwrap() >= 7.0);
    }

    #[test]
    fn palette_for_id_resolves_all_builtins() {
        for id in ["minimal", "scp-legion"] {
            assert!(palette_for_id(id).is_some());
        }
        for b in builtin_palettes() {
            assert_eq!(palette_for_id(b.id).unwrap().name, b.name);
        }
        assert!(palette_for_id("nope").is_none());
    }

    #[test]
    fn contrasting_fg_picks_dark_text_on_light_accent_in_light_theme() {
        // Light theme: fg is dark, bg is light; a light accent needs fg.
        assert_eq!(contrasting_fg("#E8F5E9", "#26251F", "#FAFAF8"), "#26251F");
        // Light theme, dark accent: needs the (light) bg.
        assert_eq!(contrasting_fg("#2F6F4F", "#26251F", "#FAFAF8"), "#FAFAF8");
    }

    #[test]
    fn json_round_trip_and_rejection() {
        let mut t = sample();
        t.scheme = ThemeScheme::Light;
        let back = theme_from_json(&theme_to_json(&t)).unwrap();
        assert_eq!(back.id, 0);
        assert_eq!(back.name, t.name);
        assert_eq!(back.accent, t.accent);
        assert_eq!(back.scheme, ThemeScheme::Light);

        let mut bad = sample();
        bad.accent = "nope".to_string();
        bad.fg = "#12".to_string();
        let err = theme_from_json(&theme_to_json(&bad)).unwrap_err();
        assert!(err.contains("accent") && err.contains("fg"), "{err}");
        assert!(theme_from_json("not json").is_err());
    }

    #[test]
    fn accent_css_has_only_accent_vars() {
        let css = generate_accent_css("#3584e4");
        assert!(css.contains("--accent-bg-color: #3584e4;"));
        assert!(css.contains("--accent-fg-color:"));
        assert!(!css.contains("--window-bg-color"));
        assert!(generate_accent_css("junk; x").contains("#3584e4"));
    }

    #[test]
    fn minimal_palette_matches_css_file() {
        let css = include_str!("../../data/themes/minimal.css");
        let m = minimal_palette();
        for c in [
            &m.bg,
            &m.bg_alt,
            &m.surface,
            &m.fg,
            &m.accent,
            &m.warning,
            &m.destructive,
        ] {
            assert!(css.to_uppercase().contains(&c.to_uppercase()), "{c}");
        }
    }
}
