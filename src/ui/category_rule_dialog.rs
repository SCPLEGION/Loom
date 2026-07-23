use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;

use crate::core::config::{CategoryRule, ConfigStore, MatchKind};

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
/// (`existing: Some(rule)`) a single `CategoryRule`. On Save, the rule is
/// written into `config` (allocating a fresh id via `config.next_rule_id`
/// when creating), the window closes, and `on_save` runs so the caller
/// (settings_dialog.rs) can refresh its own rule list.
pub fn edit_rule(
    parent: Option<&gtk::Window>,
    config: Rc<ConfigStore>,
    existing: Option<CategoryRule>,
    on_save: impl Fn() + 'static,
) {
    let is_new = existing.is_none();

    let name_entry = gtk::Entry::builder().placeholder_text("Rule name").build();
    let extensions_entry = gtk::Entry::builder()
        .placeholder_text("pdf, docx, txt (comma-separated, no dots)")
        .build();
    let icon_entry = gtk::Entry::builder()
        .placeholder_text("e.g. text-x-generic-symbolic (optional)")
        .build();
    let target_entry = gtk::Entry::builder()
        .placeholder_text("e.g. Documents")
        .build();
    let enabled_switch = gtk::Switch::builder().active(true).build();
    let auto_organize_switch = gtk::Switch::builder().active(false).build();

    let color_dialog = gtk::ColorDialog::new();
    let color_button = gtk::ColorDialogButton::new(Some(color_dialog));

    if let Some(rule) = &existing {
        name_entry.set_text(&rule.name);
        match &rule.match_kind {
            MatchKind::Extensions(exts) => extensions_entry.set_text(&exts.join(", ")),
            MatchKind::MimePrefixes(prefixes) => {
                // Editing a MIME-prefix rule here converts it to an
                // extension-based rule on save - dedicated MIME-prefix UI
                // is out of scope for this pass, extension rules cover the
                // common case.
                extensions_entry.set_text(&prefixes.join(", "));
                extensions_entry.set_tooltip_text(Some(
                    "This rule currently matches by MIME prefix; saving here converts it to extension-based matching.",
                ));
            }
        }
        if let Some(icon_name) = &rule.icon_name {
            icon_entry.set_text(icon_name);
        }
        target_entry.set_text(&rule.target_subfolder);
        enabled_switch.set_active(rule.enabled);
        auto_organize_switch.set_active(rule.auto_organize);
        if let Some(color) = &rule.color
            && let Some((r, g, b)) = parse_hex(color) {
                color_button.set_rgba(&gtk::gdk::RGBA::new(
                    r as f32 / 255.0,
                    g as f32 / 255.0,
                    b as f32 / 255.0,
                    1.0,
                ));
            }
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
    form.append(&labeled_row("Extensions", &extensions_entry));
    form.append(&labeled_row("Color", &color_button));
    form.append(&labeled_row("Icon name", &icon_entry));

    let auto_organize_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    let auto_organize_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    auto_organize_row.append(
        &gtk::Label::builder()
            .label("Auto-organize")
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    auto_organize_row.append(&auto_organize_switch);
    auto_organize_box.append(&auto_organize_row);
    auto_organize_box.append(
        &gtk::Label::builder()
            .label("Only takes effect when you explicitly run Organize \u{2014} never runs automatically in the background.")
            .halign(gtk::Align::Start)
            .wrap(true)
            .css_classes(vec!["dim-label".to_string()])
            .build(),
    );
    form.append(&auto_organize_box);

    form.append(&labeled_row("Target subfolder", &target_entry));

    let enabled_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    enabled_row.append(
        &gtk::Label::builder()
            .label("Enabled")
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    enabled_row.append(&enabled_switch);
    form.append(&enabled_row);

    let save_button = gtk::Button::builder()
        .label("Save")
        .css_classes(vec!["suggested-action".to_string()])
        .halign(gtk::Align::End)
        .build();
    form.append(&save_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(
            if is_new { "New Rule" } else { "Edit Rule" },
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
        .default_height(560)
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

    let window_save = window.clone();
    let existing_id_order = existing.as_ref().map(|r| (r.id, r.order));
    save_button.connect_clicked(move |_| {
        let name = name_entry.text().to_string();
        let name = if name.trim().is_empty() {
            "Unnamed Rule".to_string()
        } else {
            name
        };
        let extensions: Vec<String> = extensions_entry
            .text()
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let icon_name = {
            let text = icon_entry.text().to_string();
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        };
        let target_subfolder = target_entry.text().to_string();
        let enabled = enabled_switch.is_active();
        let auto_organize = auto_organize_switch.is_active();
        let rgba = color_button.rgba();
        let color = Some(format!(
            "#{:02x}{:02x}{:02x}",
            (rgba.red() * 255.0).round() as u8,
            (rgba.green() * 255.0).round() as u8,
            (rgba.blue() * 255.0).round() as u8,
        ));

        config.update(|c| {
            let (id, order) = match existing_id_order {
                Some((id, order)) => (id, order),
                None => {
                    let id = c.next_rule_id;
                    c.next_rule_id += 1;
                    let order = c
                        .category_rules
                        .iter()
                        .map(|r| r.order)
                        .max()
                        .map(|m| m + 1)
                        .unwrap_or(0);
                    (id, order)
                }
            };
            let rule = CategoryRule {
                id,
                name: name.clone(),
                match_kind: MatchKind::Extensions(extensions.clone()),
                color: color.clone(),
                icon_name: icon_name.clone(),
                enabled,
                auto_organize,
                target_subfolder: target_subfolder.clone(),
                order,
            };
            if let Some(existing) = c.category_rules.iter_mut().find(|r| r.id == id) {
                *existing = rule;
            } else {
                c.category_rules.push(rule);
            }
        });

        window_save.close();
        on_save();
    });

    window.present();
}
