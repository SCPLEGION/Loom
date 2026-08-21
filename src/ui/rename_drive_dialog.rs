use gtk::prelude::*;
use libadwaita as adw;

/// Prompts for a new filesystem label for a mounted drive, anchored to
/// `parent`. Pre-fills the entry with `current_label` (matching how a
/// rename-in-place text field for a file/folder starts from the existing
/// name). `on_submit` receives the new label; there's no `on_cancel` -
/// Escape/window-close just closes the dialog and nothing else happens,
/// same minimal-chrome convention as `archive_password_dialog`/
/// `connect_server_dialog`.
pub fn show_rename_drive_dialog(
    parent: Option<&gtk::Window>,
    current_label: &str,
    on_submit: impl Fn(String) + 'static,
) {
    let entry = gtk::Entry::builder()
        .text(current_label)
        .hexpand(true)
        .activates_default(true)
        .build();

    let rename_button = gtk::Button::builder()
        .label("Rename")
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
    content_box.append(&entry);
    content_box.append(&rename_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Rename Drive", ""))
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(360)
        .modal(true)
        .content(&toolbar_view)
        .build();
    window.set_transient_for(parent);
    window.set_default_widget(Some(&rename_button));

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

    let window_submit = window.clone();
    rename_button.connect_clicked(move |_| {
        let label = entry.text().trim().to_string();
        if label.is_empty() {
            return;
        }
        on_submit(label);
        window_submit.close();
    });

    window.present();
}
