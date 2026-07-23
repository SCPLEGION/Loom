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
