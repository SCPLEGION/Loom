use gtk::prelude::*;
use libadwaita as adw;

/// Prompts for a password to extract an encrypted `.zip`/`.7z`/`.rar`
/// archive, anchored to `parent`. `wrong_password` switches the body text to
/// "Incorrect password" wording - used when this is a retry after a failed
/// attempt, same "no empty heading" posture as other dialogs' status labels
/// (see `ui::connect_server_dialog`). `on_submit` receives the entered
/// password; there's no `on_cancel` - Escape/window-close just closes the
/// dialog and nothing else happens, matching `connect_server_dialog`'s
/// minimal chrome.
pub fn show_archive_password_prompt(
    parent: Option<&gtk::Window>,
    archive_name: &str,
    wrong_password: bool,
    on_submit: impl Fn(String) + 'static,
) {
    let body_text = if wrong_password {
        format!("Incorrect password for \u{201c}{archive_name}\u{201d}. Try again:")
    } else {
        format!(
            "\u{201c}{archive_name}\u{201d} is password protected. Enter the password to extract it:"
        )
    };
    let body_label = gtk::Label::builder()
        .label(&body_text)
        .halign(gtk::Align::Start)
        .wrap(true)
        .build();
    if wrong_password {
        body_label.add_css_class("error");
    } else {
        body_label.add_css_class("dim-label");
    }

    let password_entry = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("Password")
        .activates_default(true)
        .build();

    let extract_button = gtk::Button::builder()
        .label("Extract")
        .halign(gtk::Align::End)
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
    content_box.append(&body_label);
    content_box.append(&password_entry);
    content_box.append(&extract_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Password Required", ""))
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
    window.set_default_widget(Some(&extract_button));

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

    let extract_button_for_entry = extract_button.clone();
    password_entry.connect_activate(move |_| {
        extract_button_for_entry.emit_clicked();
    });

    let window_submit = window.clone();
    extract_button.connect_clicked(move |_| {
        let password = password_entry.text().to_string();
        if password.is_empty() {
            return;
        }
        on_submit(password);
        window_submit.close();
    });

    window.present();
}
