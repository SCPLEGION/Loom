use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::config::ConfigStore;
use crate::core::theme::CustomTheme;

/// Parses a `"#rrggbb"` (or `"rrggbb"`) hex color string into 8-bit RGB
/// components, returning `None` (rather than panicking) on any malformed
/// input.
fn parse_hex(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Sets `button`'s color from a hex string, silently doing nothing on
/// malformed input - used both to prefill from an existing theme and to
/// apply a "Start from preset" quick-fill.
fn set_hex(button: &gtk::ColorDialogButton, hex: &str) {
    if let Some((r, g, b)) = parse_hex(hex) {
        button.set_rgba(&gtk::gdk::RGBA::new(
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            1.0,
        ));
    }
}

fn read_hex(button: &gtk::ColorDialogButton) -> String {
    let rgba = button.rgba();
    format!(
        "#{:02x}{:02x}{:02x}",
        (rgba.red() * 255.0).round() as u8,
        (rgba.green() * 255.0).round() as u8,
        (rgba.blue() * 255.0).round() as u8,
    )
}

fn labeled_row(label: &str, widget: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    row.append(
        &gtk::Label::builder()
            .label(label)
            .halign(gtk::Align::Start)
            .css_classes(vec!["dim-label".to_string()])
            .build(),
    );
    row.append(widget);
    row
}

/// Opens a small `adw::Window` form to create (`existing: None`) or edit
/// (`existing: Some(theme)`) a single `CustomTheme`. On Save, the theme is
/// written into `config` (allocating a fresh id via
/// `config.next_custom_theme_id` when creating), selected as the active
/// theme and applied live via `ui::theme::apply_theme`, the window closes,
/// and `on_save` runs so the caller (`settings_dialog.rs`) can refresh its
/// own theme list/dropdown. When editing, a Delete button removes the theme
/// (after a confirm dialog) and clears `Settings.theme` if it was selected.
pub fn edit_theme(
    parent: Option<&gtk::Window>,
    config: Rc<ConfigStore>,
    existing: Option<CustomTheme>,
    on_save: impl Fn() + 'static,
) {
    let is_new = existing.is_none();
    let existing_id = existing.as_ref().map(|t| t.id);

    let name_entry = gtk::Entry::builder().placeholder_text("Theme name").build();

    let bg_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let bg_alt_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let surface_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let border_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let fg_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let fg_muted_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let accent_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let warning_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let destructive_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));

    let radius_row = adw::SpinRow::with_range(0.0, 20.0, 1.0);
    radius_row.set_title("Corner radius");

    let monospace_switch = gtk::Switch::builder().active(false).build();

    if let Some(theme) = &existing {
        name_entry.set_text(&theme.name);
        set_hex(&bg_button, &theme.bg);
        set_hex(&bg_alt_button, &theme.bg_alt);
        set_hex(&surface_button, &theme.surface);
        set_hex(&border_button, &theme.border);
        set_hex(&fg_button, &theme.fg);
        set_hex(&fg_muted_button, &theme.fg_muted);
        set_hex(&accent_button, &theme.accent);
        set_hex(&warning_button, &theme.warning);
        set_hex(&destructive_button, &theme.destructive);
        radius_row.set_value(theme.corner_radius as f64);
        monospace_switch.set_active(theme.monospace);
    } else {
        // A brand-new theme starts from the SCP Legion palette (same values
        // as "Fill from SCP Legion" below) rather than the color pickers'
        // raw GTK default (opaque black) - monospace stays off, though,
        // since a blank starting point shouldn't force a font override on
        // someone who didn't ask for the "terminal" look.
        set_hex(&bg_button, "#09090B");
        set_hex(&bg_alt_button, "#0D0D10");
        set_hex(&surface_button, "#111114");
        set_hex(&border_button, "#2A2A2F");
        set_hex(&fg_button, "#E4E4E7");
        set_hex(&fg_muted_button, "#52525B");
        set_hex(&accent_button, "#4ADE80");
        set_hex(&warning_button, "#FACC15");
        set_hex(&destructive_button, "#EF4444");
        radius_row.set_value(0.0);
    }

    let form = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    form.append(&labeled_row("Name", &name_entry));

    let preset_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let scp_legion_preset_button = gtk::Button::builder().label("Fill from SCP Legion").build();
    let minimal_preset_button = gtk::Button::builder().label("Fill from Minimal").build();
    preset_row.append(&scp_legion_preset_button);
    preset_row.append(&minimal_preset_button);
    form.append(&preset_row);

    {
        let bg_button = bg_button.clone();
        let bg_alt_button = bg_alt_button.clone();
        let surface_button = surface_button.clone();
        let border_button = border_button.clone();
        let fg_button = fg_button.clone();
        let fg_muted_button = fg_muted_button.clone();
        let accent_button = accent_button.clone();
        let warning_button = warning_button.clone();
        let destructive_button = destructive_button.clone();
        let radius_row = radius_row.clone();
        let monospace_switch = monospace_switch.clone();
        scp_legion_preset_button.connect_clicked(move |_| {
            set_hex(&bg_button, "#09090B");
            set_hex(&bg_alt_button, "#0D0D10");
            set_hex(&surface_button, "#111114");
            set_hex(&border_button, "#2A2A2F");
            set_hex(&fg_button, "#E4E4E7");
            set_hex(&fg_muted_button, "#52525B");
            set_hex(&accent_button, "#4ADE80");
            set_hex(&warning_button, "#FACC15");
            set_hex(&destructive_button, "#EF4444");
            radius_row.set_value(0.0);
            monospace_switch.set_active(true);
        });
    }
    {
        let bg_button = bg_button.clone();
        let bg_alt_button = bg_alt_button.clone();
        let surface_button = surface_button.clone();
        let border_button = border_button.clone();
        let fg_button = fg_button.clone();
        let fg_muted_button = fg_muted_button.clone();
        let accent_button = accent_button.clone();
        let warning_button = warning_button.clone();
        let destructive_button = destructive_button.clone();
        let radius_row = radius_row.clone();
        let monospace_switch = monospace_switch.clone();
        minimal_preset_button.connect_clicked(move |_| {
            set_hex(&bg_button, "#1E1E1E");
            set_hex(&bg_alt_button, "#1A1A1A");
            set_hex(&surface_button, "#242424");
            set_hex(&border_button, "#333333");
            set_hex(&fg_button, "#E0E0E0");
            set_hex(&fg_muted_button, "#6E6E6E");
            set_hex(&accent_button, "#8A8A8A");
            set_hex(&warning_button, "#FACC15");
            set_hex(&destructive_button, "#EF4444");
            radius_row.set_value(6.0);
            monospace_switch.set_active(false);
        });
    }

    form.append(&labeled_row("Background", &bg_button));
    form.append(&labeled_row("Background (chrome)", &bg_alt_button));
    form.append(&labeled_row("Surface (inputs/hover)", &surface_button));
    form.append(&labeled_row("Border", &border_button));
    form.append(&labeled_row("Text", &fg_button));
    form.append(&labeled_row("Text (muted)", &fg_muted_button));
    form.append(&labeled_row("Accent", &accent_button));
    form.append(&labeled_row("Warning", &warning_button));
    form.append(&labeled_row("Destructive", &destructive_button));

    form.append(&radius_row);

    let monospace_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    monospace_row.append(
        &gtk::Label::builder()
            .label("Monospace")
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    monospace_row.append(&monospace_switch);
    form.append(&monospace_row);

    let actions_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();

    let delete_button = gtk::Button::builder()
        .label("Delete")
        .css_classes(vec!["destructive-action".to_string()])
        .build();
    if existing_id.is_some() {
        actions_row.append(&delete_button);
    }

    let spacer = gtk::Box::builder().hexpand(true).build();
    actions_row.append(&spacer);

    let save_button = gtk::Button::builder()
        .label("Save")
        .css_classes(vec!["suggested-action".to_string()])
        .build();
    actions_row.append(&save_button);

    form.append(&actions_row);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(
            if is_new { "New Theme" } else { "Edit Theme" },
            "",
        ))
        .build();

    let scrolled = gtk::ScrolledWindow::builder()
        .child(&form)
        .vexpand(true)
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&scrolled));

    let window = adw::Window::builder()
        .default_width(420)
        .default_height(680)
        .modal(true)
        .content(&toolbar_view)
        .build();
    window.set_transient_for(parent);

    let key_controller = gtk::EventControllerKey::new();
    let window_esc = window.clone();
    key_controller.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gtk::gdk::Key::Escape {
            window_esc.close();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(key_controller);

    let on_save = Rc::new(on_save);

    if let Some(id) = existing_id {
        let window_delete = window.clone();
        let config_delete = config.clone();
        let name_for_confirm = existing
            .as_ref()
            .map(|t| t.name.clone())
            .unwrap_or_default();
        let parent_for_confirm = parent.cloned();
        let on_save_delete = on_save.clone();
        delete_button.connect_clicked(move |_| {
            let window_confirm = window_delete.clone();
            let config_confirm = config_delete.clone();
            let on_save_confirm = on_save_delete.clone();
            let target_theme_id = format!("custom:{id}");
            crate::ui::dialogs::confirm(
                parent_for_confirm.as_ref(),
                "Delete Theme?",
                &format!(
                    "This permanently deletes \"{name_for_confirm}\". This action cannot be undone."
                ),
                "Delete",
                true,
                move || {
                    config_confirm.update(|c| {
                        c.custom_themes.retain(|t| t.id != id);
                        if c.settings.theme.as_deref() == Some(target_theme_id.as_str()) {
                            c.settings.theme = None;
                        }
                    });
                    crate::ui::theme::apply_theme(
                        config_confirm.snapshot().settings.theme.as_deref(),
                        &config_confirm.snapshot().custom_themes,
                    );
                    window_confirm.close();
                    on_save_confirm();
                },
            );
        });
    }

    let window_save = window.clone();
    let config_save = config.clone();
    let on_save_save = on_save.clone();
    save_button.connect_clicked(move |_| {
        let name = name_entry.text().to_string();
        let name = if name.trim().is_empty() {
            "Custom Theme".to_string()
        } else {
            name
        };
        let bg = read_hex(&bg_button);
        let bg_alt = read_hex(&bg_alt_button);
        let surface = read_hex(&surface_button);
        let border = read_hex(&border_button);
        let fg = read_hex(&fg_button);
        let fg_muted = read_hex(&fg_muted_button);
        let accent = read_hex(&accent_button);
        let warning = read_hex(&warning_button);
        let destructive = read_hex(&destructive_button);
        let corner_radius = radius_row.value() as u8;
        let monospace = monospace_switch.is_active();

        config_save.update(|c| {
            let id = existing_id.unwrap_or_else(|| {
                let id = c.next_custom_theme_id;
                c.next_custom_theme_id += 1;
                id
            });
            let theme = CustomTheme {
                id,
                name: name.clone(),
                bg: bg.clone(),
                bg_alt: bg_alt.clone(),
                surface: surface.clone(),
                border: border.clone(),
                fg: fg.clone(),
                fg_muted: fg_muted.clone(),
                accent: accent.clone(),
                warning: warning.clone(),
                destructive: destructive.clone(),
                corner_radius,
                monospace,
            };
            if let Some(existing) = c.custom_themes.iter_mut().find(|t| t.id == id) {
                *existing = theme;
            } else {
                c.custom_themes.push(theme);
            }
            // A brand-new theme is applied straight away, but editing a saved
            // theme that isn't the active one must not silently switch the
            // whole app over to it.
            let theme_key = format!("custom:{id}");
            if existing_id.is_none() || c.settings.theme.as_deref() == Some(theme_key.as_str()) {
                c.settings.theme = Some(theme_key);
            }
        });
        crate::ui::theme::apply_theme(
            config_save.snapshot().settings.theme.as_deref(),
            &config_save.snapshot().custom_themes,
        );
        window_save.close();
        on_save_save();
    });

    window.present();
}
