use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::config::ConfigStore;
use crate::core::theme::{CustomTheme, ThemeScheme, parse_hex_color};

/// Sets `button`'s color from a hex string, silently doing nothing on
/// malformed input - used both to prefill from an existing theme and to
/// apply a "Fill from ..." quick-fill.
pub fn set_hex(button: &gtk::ColorDialogButton, hex: &str) {
    if let Some((r, g, b)) = parse_hex_color(hex) {
        button.set_rgba(&gtk::gdk::RGBA::new(
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            1.0,
        ));
    }
}

pub fn read_hex(button: &gtk::ColorDialogButton) -> String {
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

/// All the editor's input widgets, so reading/filling/observing them is one
/// method call instead of nine clones per closure.
#[derive(Clone)]
struct Form {
    name: gtk::Entry,
    bg: gtk::ColorDialogButton,
    bg_alt: gtk::ColorDialogButton,
    surface: gtk::ColorDialogButton,
    border: gtk::ColorDialogButton,
    fg: gtk::ColorDialogButton,
    fg_muted: gtk::ColorDialogButton,
    accent: gtk::ColorDialogButton,
    warning: gtk::ColorDialogButton,
    destructive: gtk::ColorDialogButton,
    radius: adw::SpinRow,
    monospace: gtk::Switch,
    scheme: adw::ComboRow,
}

impl Form {
    fn new() -> Self {
        let button = || gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
        let radius = adw::SpinRow::with_range(0.0, 20.0, 1.0);
        radius.set_title("Corner radius");
        let scheme = adw::ComboRow::builder()
            .title("Light / dark")
            .subtitle("Auto picks from the background color")
            .model(&gtk::StringList::new(&["Auto", "Light", "Dark"]))
            .build();
        Form {
            name: gtk::Entry::builder().placeholder_text("Theme name").build(),
            bg: button(),
            bg_alt: button(),
            surface: button(),
            border: button(),
            fg: button(),
            fg_muted: button(),
            accent: button(),
            warning: button(),
            destructive: button(),
            radius,
            monospace: gtk::Switch::builder().active(false).build(),
            scheme,
        }
    }

    /// Fills colors, radius, monospace and scheme (not the name).
    fn fill(&self, t: &CustomTheme) {
        set_hex(&self.bg, &t.bg);
        set_hex(&self.bg_alt, &t.bg_alt);
        set_hex(&self.surface, &t.surface);
        set_hex(&self.border, &t.border);
        set_hex(&self.fg, &t.fg);
        set_hex(&self.fg_muted, &t.fg_muted);
        set_hex(&self.accent, &t.accent);
        set_hex(&self.warning, &t.warning);
        set_hex(&self.destructive, &t.destructive);
        self.radius.set_value(t.corner_radius as f64);
        self.monospace.set_active(t.monospace);
        self.scheme.set_selected(match t.scheme {
            ThemeScheme::Auto => 0,
            ThemeScheme::Light => 1,
            ThemeScheme::Dark => 2,
        });
    }

    fn read(&self, id: u64) -> CustomTheme {
        let name = self.name.text().to_string();
        CustomTheme {
            id,
            name: if name.trim().is_empty() {
                "Custom Theme".to_string()
            } else {
                name
            },
            bg: read_hex(&self.bg),
            bg_alt: read_hex(&self.bg_alt),
            surface: read_hex(&self.surface),
            border: read_hex(&self.border),
            fg: read_hex(&self.fg),
            fg_muted: read_hex(&self.fg_muted),
            accent: read_hex(&self.accent),
            warning: read_hex(&self.warning),
            destructive: read_hex(&self.destructive),
            corner_radius: self.radius.value() as u8,
            monospace: self.monospace.is_active(),
            scheme: match self.scheme.selected() {
                1 => ThemeScheme::Light,
                2 => ThemeScheme::Dark,
                _ => ThemeScheme::Auto,
            },
        }
    }

    /// Calls `f` whenever any visual field changes (drives the live preview).
    fn connect_changed(&self, f: Rc<dyn Fn()>) {
        for button in [
            &self.bg,
            &self.bg_alt,
            &self.surface,
            &self.border,
            &self.fg,
            &self.fg_muted,
            &self.accent,
            &self.warning,
            &self.destructive,
        ] {
            let f = f.clone();
            button.connect_rgba_notify(move |_| f());
        }
        let f1 = f.clone();
        self.radius.connect_value_notify(move |_| f1());
        let f2 = f.clone();
        self.monospace.connect_active_notify(move |_| f2());
        self.scheme.connect_selected_notify(move |_| f());
    }
}

/// Asks for confirmation, then deletes custom theme `id`: removes it from
/// the config, clears every `Settings` reference to it (single, light and
/// dark slots), re-applies the active theme and finally runs `on_done`.
/// Shared by the editor's Delete button and the Settings trash button.
pub fn confirm_delete_theme(
    parent: Option<&gtk::Window>,
    config: Rc<ConfigStore>,
    id: u64,
    name: &str,
    on_done: impl Fn() + 'static,
) {
    let key = format!("custom:{id}");
    crate::ui::dialogs::confirm(
        parent,
        "Delete Theme?",
        &format!("This permanently deletes \"{name}\". This action cannot be undone."),
        "Delete",
        true,
        move || {
            config.update(|c| {
                c.custom_themes.retain(|t| t.id != id);
                for slot in [
                    &mut c.settings.theme,
                    &mut c.settings.theme_light,
                    &mut c.settings.theme_dark,
                ] {
                    if slot.as_deref() == Some(key.as_str()) {
                        *slot = None;
                    }
                }
            });
            crate::ui::theme::apply_config(&config.snapshot());
            on_done();
        },
    );
}

/// Opens the editor to create (`existing: None`) or edit
/// (`existing: Some(theme)`) a single `CustomTheme`. See [`edit_theme_from`].
pub fn edit_theme(
    parent: Option<&gtk::Window>,
    config: Rc<ConfigStore>,
    existing: Option<CustomTheme>,
    on_save: impl Fn() + 'static,
) {
    edit_theme_from(parent, config, existing, None, on_save);
}

/// Opens a small `adw::Window` form to create or edit a `CustomTheme`.
/// `existing: Some(..)` edits that saved theme; otherwise a new theme is
/// created, starting from `prefill` (e.g. a duplicate) or the SCP Legion
/// palette. Every change is previewed live on the whole app; closing the
/// window without saving restores the configured theme. On Save the theme is
/// written into `config` (allocating a fresh id when creating), a new theme
/// is selected as the active one, the window closes, and `on_save` runs so
/// the caller can refresh its theme list. When editing, a Delete button
/// removes the theme (after a confirm dialog).
pub fn edit_theme_from(
    parent: Option<&gtk::Window>,
    config: Rc<ConfigStore>,
    existing: Option<CustomTheme>,
    prefill: Option<CustomTheme>,
    on_save: impl Fn() + 'static,
) {
    let is_new = existing.is_none();
    let existing_id = existing.as_ref().map(|t| t.id);
    // Captured before any live preview can force a scheme (which would change
    // `is_dark()` and so which slot is "in effect").
    let slot = crate::ui::settings_dialog::target_slot(&config);

    let form = Form::new();
    // A brand-new theme starts from the SCP Legion palette rather than the
    // color pickers' raw GTK default (opaque black) - but with monospace
    // off, since a blank starting point shouldn't force a font override on
    // someone who didn't ask for the "terminal" look.
    let base = existing.clone().or(prefill).unwrap_or_else(|| {
        let mut t = crate::core::theme::scp_legion_palette();
        t.monospace = false;
        t
    });
    form.name.set_text(&base.name);
    form.fill(&base);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    body.append(&labeled_row("Name", &form.name));

    let preset_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let scp_legion_preset_button = gtk::Button::builder().label("Fill from SCP Legion").build();
    let minimal_preset_button = gtk::Button::builder().label("Fill from Minimal").build();
    preset_row.append(&scp_legion_preset_button);
    preset_row.append(&minimal_preset_button);
    body.append(&preset_row);

    {
        let form = form.clone();
        scp_legion_preset_button
            .connect_clicked(move |_| form.fill(&crate::core::theme::scp_legion_palette()));
    }
    {
        let form = form.clone();
        minimal_preset_button
            .connect_clicked(move |_| form.fill(&crate::core::theme::minimal_palette()));
    }

    body.append(&labeled_row("Background", &form.bg));
    body.append(&labeled_row("Background (chrome)", &form.bg_alt));
    body.append(&labeled_row("Surface (inputs/hover)", &form.surface));
    body.append(&labeled_row("Border", &form.border));
    body.append(&labeled_row("Text", &form.fg));
    body.append(&labeled_row("Text (muted)", &form.fg_muted));
    body.append(&labeled_row("Accent", &form.accent));
    body.append(&labeled_row("Warning", &form.warning));
    body.append(&labeled_row("Destructive", &form.destructive));

    body.append(&form.radius);
    body.append(&form.scheme);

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
    monospace_row.append(&form.monospace);
    body.append(&monospace_row);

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

    actions_row.append(&gtk::Box::builder().hexpand(true).build());

    let save_button = gtk::Button::builder()
        .label("Save")
        .css_classes(vec!["suggested-action".to_string()])
        .build();
    actions_row.append(&save_button);

    body.append(&actions_row);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(
            if is_new { "New Theme" } else { "Edit Theme" },
            "",
        ))
        .build();

    let scrolled = gtk::ScrolledWindow::builder()
        .child(&body)
        .vexpand(true)
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&scrolled));

    let window = adw::Window::builder()
        .default_width(420)
        .default_height(720)
        .modal(true)
        .content(&toolbar_view)
        .build();
    window.set_transient_for(parent);

    // Live preview: any field change re-themes the whole app with the
    // unsaved values; closing the window (saved or not) puts the configured
    // theme back.
    {
        let form = form.clone();
        form.clone().connect_changed(Rc::new(move || {
            crate::ui::theme::apply_custom_theme_preview(&form.read(0));
        }));
    }
    {
        let config = config.clone();
        window.connect_close_request(move |_| {
            crate::ui::theme::set_preview_active(false);
            crate::ui::theme::apply_config(&config.snapshot());
            glib::Propagation::Proceed
        });
    }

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

    if let (Some(id), Some(theme)) = (existing_id, existing.as_ref()) {
        let window_delete = window.clone();
        let config_delete = config.clone();
        let name = theme.name.clone();
        let parent_for_confirm = parent.cloned();
        let on_save_delete = on_save.clone();
        delete_button.connect_clicked(move |_| {
            let window_confirm = window_delete.clone();
            let on_save_confirm = on_save_delete.clone();
            confirm_delete_theme(
                parent_for_confirm.as_ref(),
                config_delete.clone(),
                id,
                &name,
                move || {
                    window_confirm.close();
                    on_save_confirm();
                },
            );
        });
    }

    let window_save = window.clone();
    let config_save = config.clone();
    save_button.connect_clicked(move |_| {
        config_save.update(|c| {
            let id = existing_id.unwrap_or_else(|| {
                let id = c.next_custom_theme_id;
                c.next_custom_theme_id += 1;
                id
            });
            let theme = form.read(id);
            if let Some(existing) = c.custom_themes.iter_mut().find(|t| t.id == id) {
                *existing = theme;
            } else {
                c.custom_themes.push(theme);
            }
            // A brand-new theme is applied straight away, but editing a saved
            // theme that isn't the active one must not silently switch the
            // whole app over to it.
            let theme_key = format!("custom:{id}");
            let is_active = [
                &c.settings.theme,
                &c.settings.theme_light,
                &c.settings.theme_dark,
            ]
            .iter()
            .any(|s| s.as_deref() == Some(theme_key.as_str()));
            if existing_id.is_none() && !is_active {
                // New theme: assign it to the slot in effect when the editor
                // opened (single, or light/dark in follow-system mode).
                slot.set(&mut c.settings, Some(theme_key));
            }
        });
        // The close-request handler re-applies the saved config.
        window_save.close();
        on_save();
    });

    window.present();
}
