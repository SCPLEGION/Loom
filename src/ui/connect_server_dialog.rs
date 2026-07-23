use gtk::prelude::*;
use libadwaita as adw;

use crate::core::app_state::AppState;

const SUPPORTED_SCHEMES: [&str; 7] =
    ["smb://", "sftp://", "ssh://", "ftp://", "ftps://", "dav://", "davs://"];

/// "Connect to Server" (View > Network locations - Thunar/Nautilus parity,
/// see `docs/comparison.md`). Mounts an `smb://`/`sftp://`/`ftp://`/`dav://`
/// address via GIO's `mount_enclosing_volume` and navigates straight into
/// it once mounted.
///
/// Deliberately does no custom authentication UI: `gtk::MountOperation` is
/// GTK's own ready-made `GMountOperation` implementation - it pops up its
/// own native username/password/domain prompt (anchored to `parent`)
/// whenever the GVfs backend asks for credentials, so this dialog never
/// needs to know anything about SMB/SFTP auth itself.
///
/// No URI-based I/O anywhere here or downstream: once GVfs mounts a share,
/// `gvfsd-fuse` exposes it at a real local path
/// (`$XDG_RUNTIME_DIR/gvfs/...`) that `gio::File::path()` returns directly -
/// `state.navigate_to` gets a plain `PathBuf` and the existing
/// `std::fs`-based scanning/file-ops layer browses it exactly like any
/// other directory, unmodified.
pub fn show_connect_to_server(parent: Option<&gtk::Window>, state: AppState) {
    let address_entry = gtk::Entry::builder()
        .placeholder_text("smb://server/share or sftp://user@host/path")
        .hexpand(true)
        .build();

    let hint_label = gtk::Label::builder()
        .label("Supported: smb:// (Windows/Samba), sftp:// / ssh:// (SSH), ftp://, dav:// (WebDAV)")
        .halign(gtk::Align::Start)
        .wrap(true)
        .css_classes(vec!["dim-label".to_string()])
        .build();

    let status_label = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .wrap(true)
        .visible(false)
        .css_classes(vec!["dim-label".to_string()])
        .build();

    let connect_button = gtk::Button::builder()
        .label("Connect")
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
    content_box.append(&hint_label);
    content_box.append(&address_entry);
    content_box.append(&connect_button);
    content_box.append(&status_label);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Connect to Server", ""))
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(440)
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

    let connect_button_for_entry = connect_button.clone();
    address_entry.connect_activate(move |_| {
        connect_button_for_entry.emit_clicked();
    });

    let window_connect = window.clone();
    connect_button.connect_clicked(move |connect_button| {
        let address = address_entry.text().trim().to_string();
        if address.is_empty() {
            return;
        }

        if !SUPPORTED_SCHEMES.iter().any(|scheme| address.starts_with(scheme)) {
            status_label.remove_css_class("dim-label");
            status_label.add_css_class("error");
            status_label.set_label("Address must start with smb://, sftp://, ssh://, ftp://, ftps://, dav://, or davs://");
            status_label.set_visible(true);
            return;
        }

        status_label.remove_css_class("error");
        status_label.add_css_class("dim-label");
        status_label.set_label("Connecting\u{2026}");
        status_label.set_visible(true);
        connect_button.set_sensitive(false);

        let file = gio::File::for_uri(&address);
        let mount_operation = gtk::MountOperation::new(Some(&window_connect));

        let status_label = status_label.clone();
        let connect_button = connect_button.clone();
        let window = window_connect.clone();
        let state = state.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = file
                .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&mount_operation))
                .await;

            // Already being mounted (e.g. a second "Connect to Server" to the
            // same share) isn't a failure from the user's point of view -
            // the share is reachable either way, so this still navigates in.
            let reachable =
                result.is_ok() || matches!(&result, Err(err) if err.matches(gio::IOErrorEnum::AlreadyMounted));

            if reachable {
                match file.path() {
                    Some(path) => {
                        state.navigate_to(path);
                        window.close();
                        return;
                    }
                    None => {
                        status_label.remove_css_class("dim-label");
                        status_label.add_css_class("error");
                        status_label.set_label(
                            "Connected, but this GVfs backend doesn't expose a local path to browse.",
                        );
                    }
                }
            } else if let Err(err) = result {
                status_label.remove_css_class("dim-label");
                status_label.add_css_class("error");
                status_label.set_label(&format!("Failed to connect: {err}"));
            }
            connect_button.set_sensitive(true);
        });
    });

    window.present();
}
