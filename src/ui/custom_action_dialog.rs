use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;

use crate::core::config::{ConfigStore, CustomAction};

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
/// (`existing: Some(action)`) a single `CustomAction`. Same structure as
/// `category_rule_dialog::edit_rule` - on Save, writes into `config`
/// (allocating a fresh id via `config.next_custom_action_id` when
/// creating), closes, and runs `on_save` so the caller (settings_dialog.rs)
/// can refresh its own list.
pub fn edit_action(
    parent: Option<&gtk::Window>,
    config: Rc<ConfigStore>,
    existing: Option<CustomAction>,
    on_save: impl Fn() + 'static,
) {
    let is_new = existing.is_none();

    let name_entry = gtk::Entry::builder()
        .placeholder_text("Action name")
        .build();
    let command_entry = gtk::Entry::builder()
        .placeholder_text("e.g. code %f")
        .build();
    let enabled_switch = gtk::Switch::builder().active(true).build();

    if let Some(action) = &existing {
        name_entry.set_text(&action.name);
        command_entry.set_text(&action.command);
        enabled_switch.set_active(action.enabled);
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
    form.append(&labeled_row("Command", &command_entry));
    form.append(
        &gtk::Label::builder()
            .label(
                "Runs as a shell command. %f is replaced with the selected file(s) \
                 (space-separated, each individually quoted), %d with the current folder. \
                 Both are safe to use even when a name contains spaces or quotes.",
            )
            .halign(gtk::Align::Start)
            .wrap(true)
            .css_classes(vec!["dim-label".to_string()])
            .build(),
    );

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
            if is_new {
                "New Custom Action"
            } else {
                "Edit Custom Action"
            },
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
        .default_height(320)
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
    let existing_id_order = existing.as_ref().map(|a| (a.id, a.order));
    save_button.connect_clicked(move |_| {
        let name = name_entry.text().to_string();
        let name = if name.trim().is_empty() {
            "Unnamed Action".to_string()
        } else {
            name
        };
        let command = command_entry.text().to_string();
        let enabled = enabled_switch.is_active();

        config.update(|c| {
            let (id, order) = match existing_id_order {
                Some((id, order)) => (id, order),
                None => {
                    let id = c.next_custom_action_id;
                    c.next_custom_action_id += 1;
                    let order = c
                        .custom_actions
                        .iter()
                        .map(|a| a.order)
                        .max()
                        .map(|m| m + 1)
                        .unwrap_or(0);
                    (id, order)
                }
            };
            let action = CustomAction {
                id,
                name: name.clone(),
                command: command.clone(),
                enabled,
                order,
            };
            if let Some(existing) = c.custom_actions.iter_mut().find(|a| a.id == id) {
                *existing = action;
            } else {
                c.custom_actions.push(action);
            }
        });

        window_save.close();
        on_save();
    });

    window.present();
}
