use gtk::prelude::*;
use libadwaita as adw;

use crate::core::app_state::CompressFormat;

/// Prompts for a format (Zip or 7z - the two formats this app can write
/// with encryption, see `AppState::compress_selected`'s doc comment) and a
/// password, then hands both to `on_submit`. Requires the password to be
/// entered twice and match before enabling the Compress button, the same
/// "confirm on write, not on read" convention as any password-setting UI
/// (unlike `ui::archive_password_dialog`, which only ever reads an existing
/// password once).
pub fn show_compress_password_prompt(
    parent: Option<&gtk::Window>,
    on_submit: impl Fn(CompressFormat, String) + 'static,
) {
    let format_dropdown = gtk::DropDown::from_strings(&["Zip", "7z"]);

    let password_entry = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("Password")
        .build();
    let confirm_entry = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("Confirm password")
        .activates_default(true)
        .build();

    let status_label = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .wrap(true)
        .visible(false)
        .css_classes(vec!["error".to_string()])
        .build();

    let compress_button = gtk::Button::builder()
        .label("Compress")
        .halign(gtk::Align::End)
        .sensitive(false)
        .css_classes(vec!["suggested-action".to_string()])
        .build();

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();
    content_box.append(&format_dropdown);
    content_box.append(&password_entry);
    content_box.append(&confirm_entry);
    content_box.append(&status_label);
    content_box.append(&compress_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Compress with Password", ""))
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(380)
        .modal(true)
        .content(&toolbar_view)
        .build();
    window.set_transient_for(parent);
    window.set_default_widget(Some(&compress_button));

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

    // Enabled only once both fields are non-empty and match - checked live
    // on every keystroke in either field, same "validate as you type"
    // pattern `connect_server_dialog`'s scheme check uses, just without a
    // hard error until the user actually tries to submit a mismatch.
    let check_match = {
        let password_entry = password_entry.clone();
        let confirm_entry = confirm_entry.clone();
        let status_label = status_label.clone();
        let compress_button = compress_button.clone();
        move || {
            let password = password_entry.text();
            let confirm = confirm_entry.text();
            let mismatched = !confirm.is_empty() && password != confirm;
            status_label.set_visible(mismatched);
            if mismatched {
                status_label.set_label("Passwords don't match");
            }
            compress_button.set_sensitive(!password.is_empty() && password == confirm);
        }
    };
    let check_match_for_password = check_match.clone();
    password_entry.connect_changed(move |_| check_match_for_password());
    confirm_entry.connect_changed(move |_| check_match());

    let confirm_entry_for_password = confirm_entry.clone();
    password_entry.connect_activate(move |_| {
        confirm_entry_for_password.grab_focus();
    });
    let compress_button_for_confirm = compress_button.clone();
    confirm_entry.connect_activate(move |_| {
        compress_button_for_confirm.emit_clicked();
    });

    let window_submit = window.clone();
    compress_button.connect_clicked(move |_| {
        let format = match format_dropdown.selected() {
            1 => CompressFormat::SevenZ,
            _ => CompressFormat::Zip,
        };
        let password = password_entry.text().to_string();
        if password.is_empty() || password != confirm_entry.text() {
            return;
        }
        on_submit(format, password);
        window_submit.close();
    });

    window.present();
}
