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
@define-color window_bg_color @bg;\n\
@define-color window_fg_color @fg;\n\
@define-color view_bg_color @bg;\n\
@define-color view_fg_color @fg;\n\
@define-color headerbar_bg_color @bg_alt;\n\
@define-color headerbar_fg_color @fg;\n\
@define-color headerbar_border_color @border;\n\
@define-color sidebar_bg_color @bg_alt;\n\
@define-color sidebar_fg_color @fg;\n\
@define-color popover_bg_color @bg_alt;\n\
@define-color popover_fg_color @fg;\n\
@define-color card_bg_color @bg_alt;\n\
@define-color card_fg_color @fg;\n\
@define-color dialog_bg_color @bg_alt;\n\
@define-color dialog_fg_color @fg;\n\
@define-color accent_color @accent;\n\
@define-color accent_bg_color @accent;\n\
@define-color accent_fg_color @fg;\n\
@define-color destructive_color @destructive;\n\
@define-color destructive_bg_color @destructive;\n\
@define-color destructive_fg_color @fg;\n\
@define-color warning_color @warning;\n\
@define-color warning_bg_color @warning;\n\
@define-color success_color @accent;\n\
@define-color success_bg_color @accent;\n\
@define-color borders @border;\n\
\n\
{font_rule}\
window,\n\
.background {{\n\
  background-color: @bg;\n\
  color: @fg;\n\
}}\n\
\n\
headerbar {{\n\
  background-color: @bg_alt;\n\
  color: @fg;\n\
  border-bottom: 1px solid @border;\n\
  box-shadow: none;\n\
}}\n\
\n\
button {{\n\
  background-color: transparent;\n\
  color: @fg;\n\
  border: 1px solid @border;\n\
  border-radius: {radius}px;\n\
  transition: background-color 100ms ease, border-color 100ms ease, color 100ms ease;\n\
}}\n\
button:hover {{\n\
  background-color: @surface;\n\
  border-color: @accent;\n\
}}\n\
button:active,\n\
button:checked {{\n\
  background-color: @surface;\n\
}}\n\
button.suggested-action {{\n\
  background-color: alpha(@accent, 0.15);\n\
  border-color: alpha(@accent, 0.4);\n\
  color: @accent;\n\
}}\n\
button.suggested-action:hover {{\n\
  background-color: alpha(@accent, 0.25);\n\
  border-color: @accent;\n\
}}\n\
button.destructive-action {{\n\
  border-color: alpha(@destructive, 0.4);\n\
  color: @destructive;\n\
}}\n\
button.destructive-action:hover {{\n\
  border-color: @destructive;\n\
}}\n\
button.flat {{\n\
  border-color: transparent;\n\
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
list,\n\
.view,\n\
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
row {{\n\
  transition: background-color 100ms ease;\n\
}}\n\
row:hover {{\n\
  background-color: @surface;\n\
}}\n\
row:selected,\n\
columnview row:selected {{\n\
  background-color: alpha(@accent, 0.15);\n\
  color: @fg;\n\
}}\n\
\n\
.sidebar,\n\
.navigation-sidebar {{\n\
  background-color: @bg_alt;\n\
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
  background-color: @bg_alt;\n\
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
            "window,",
            "headerbar {",
            "button {",
            "entry,",
            "checkbutton check,",
            "switch {",
            "columnview > header,",
            "row:selected,",
            ".sidebar,",
            "toast {",
            "tooltip {",
            "scrollbar slider {",
            "popover contents {",
            "progressbar > trough {",
            "separator {",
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
}
