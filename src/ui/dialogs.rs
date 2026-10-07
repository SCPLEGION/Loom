use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

pub fn prompt_text(
    parent: Option<&gtk::Window>,
    heading: &str,
    initial_text: &str,
    confirm_label: &str,
    on_confirm: impl Fn(String) + 'static,
) {
    prompt_text_selecting(
        parent,
        heading,
        initial_text,
        confirm_label,
        None,
        on_confirm,
    );
}

/// Like `prompt_text`, but preselects the character range `select` (e.g. a
/// file's stem) instead of the whole text.
pub fn prompt_text_selecting(
    parent: Option<&gtk::Window>,
    heading: &str,
    initial_text: &str,
    confirm_label: &str,
    select: Option<(i32, i32)>,
    on_confirm: impl Fn(String) + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(heading), None);

    let entry = gtk::Entry::builder().text(initial_text).build();
    dialog.set_extra_child(Some(&entry));

    dialog.add_response("cancel", "Cancel");
    dialog.add_response("confirm", confirm_label);
    dialog.set_default_response(Some("confirm"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);

    let on_confirm = Rc::new(on_confirm);

    let dialog_activate = dialog.clone();
    let entry_activate = entry.clone();
    let on_confirm_activate = on_confirm.clone();
    entry.connect_activate(move |_| {
        on_confirm_activate(entry_activate.text().to_string());
        dialog_activate.close();
    });

    let entry_response = entry.clone();
    dialog.connect_response(None, move |dialog, response| {
        if response == "confirm" {
            on_confirm(entry_response.text().to_string());
        }
        dialog.close();
    });

    dialog.present(parent);
    entry.grab_focus();
    if let Some((start, end)) = select {
        // grab_focus selects everything; override once the dialog is mapped.
        let entry = entry.clone();
        glib::idle_add_local_once(move || {
            entry.select_region(start, end);
        });
    }
}

/// "Select by Pattern" prompt: a glob entry plus an "add to selection"
/// switch. `on_confirm` gets `(patterns, add_to_selection)`.
pub fn prompt_pattern(parent: Option<&gtk::Window>, on_confirm: impl Fn(String, bool) + 'static) {
    let dialog = adw::AlertDialog::new(
        Some("Select by Pattern"),
        Some("Glob patterns separated by \";\", e.g. *.jpg;*.png or IMG_????.*"),
    );

    let entry = gtk::Entry::builder()
        .placeholder_text("*.jpg;*.png")
        .activates_default(true)
        .build();
    let add_check = gtk::CheckButton::with_label("Add to current selection");
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    content.append(&entry);
    content.append(&add_check);
    dialog.set_extra_child(Some(&content));

    dialog.add_response("cancel", "Cancel");
    dialog.add_response("confirm", "Select");
    dialog.set_default_response(Some("confirm"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);

    dialog.connect_response(None, move |_, response| {
        if response == "confirm" {
            on_confirm(entry.text().to_string(), add_check.is_active());
        }
    });

    dialog.present(parent);
}

pub fn confirm(
    parent: Option<&gtk::Window>,
    heading: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_confirm: impl Fn() + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));

    dialog.add_response("cancel", "Cancel");
    dialog.add_response("confirm", confirm_label);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    if destructive {
        dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    }

    dialog.connect_response(None, move |dialog, response| {
        if response == "confirm" {
            on_confirm();
        }
        dialog.close();
    });

    dialog.present(parent);
}
