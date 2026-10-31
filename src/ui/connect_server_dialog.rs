use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;

const SUPPORTED_SCHEMES: [&str; 7] = [
    "smb://", "sftp://", "ssh://", "ftp://", "ftps://", "dav://", "davs://",
];

// Same "small, global, most-recent-first" shape as a shell/browser history,
// not a full bookmark manager - capped so `Settings.network_history` (and
// this dialog's "Recent" list) can't grow without bound across a long-lived
// config.json.
const NETWORK_HISTORY_LIMIT: usize = 8;

/// Removes a `user:pass@` (or `user@`) prefix from the authority of a URL so
/// credentials typed into the address never reach the saved history.
fn strip_userinfo(address: &str) -> String {
    let Some(scheme_end) = address.find("://") else {
        return address.to_string();
    };
    let (scheme, rest) = address.split_at(scheme_end + 3);
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    match authority.rfind('@') {
        Some(at) => format!("{scheme}{}{tail}", &authority[at + 1..]),
        None => address.to_string(),
    }
}

/// Moves `address` to the front of `history` (removing any prior occurrence
/// first, so reconnecting to the same server doesn't create a duplicate
/// entry) and truncates to `NETWORK_HISTORY_LIMIT`.
fn record_network_history(history: &mut Vec<String>, address: &str) {
    let address = strip_userinfo(address);
    let address = address.as_str();
    history.retain(|existing| existing != address);
    history.insert(0, address.to_string());
    history.truncate(NETWORK_HISTORY_LIMIT);
}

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

    // Recent addresses (most recent first) - only shown at all when there's
    // history to show, same "no empty heading" treatment `ui::sidebar` uses
    // for its Drives section. Clicking a row fills the entry and connects
    // immediately, matching how Nautilus' own recent-servers list behaves.
    let history = state.config().snapshot().settings.network_history.clone();
    let recent_list_box = if !history.is_empty() {
        let recent_heading = gtk::Label::builder()
            .label("Recent")
            .halign(gtk::Align::Start)
            .css_classes(vec!["dim-label".to_string()])
            .build();
        let list_box = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(vec!["boxed-list".to_string()])
            .build();
        for address in &history {
            let row = adw::ActionRow::builder()
                .title(address.as_str())
                .use_markup(false)
                .activatable(true)
                .build();
            list_box.append(&row);
        }
        content_box.append(&recent_heading);
        content_box.append(&list_box);
        Some(list_box)
    } else {
        None
    };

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
        // Ignore Enter while a connection attempt is already in flight.
        if connect_button_for_entry.is_sensitive() {
            connect_button_for_entry.emit_clicked();
        }
    });

    if let Some(recent_list_box) = recent_list_box {
        let address_entry_for_recent = address_entry.clone();
        let connect_button_for_recent = connect_button.clone();
        recent_list_box.connect_row_activated(move |_, row| {
            if let Some(action_row) = row.downcast_ref::<adw::ActionRow>() {
                if !connect_button_for_recent.is_sensitive() {
                    return;
                }
                address_entry_for_recent.set_text(&action_row.title());
                connect_button_for_recent.emit_clicked();
            }
        });
    }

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
                        let address_for_history = address.clone();
                        state.config().update(move |cfg| {
                            record_network_history(&mut cfg.settings.network_history, &address_for_history);
                        });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_userinfo_removes_credentials_only() {
        assert_eq!(
            strip_userinfo("smb://bob:pw@host/share"),
            "smb://host/share"
        );
        assert_eq!(strip_userinfo("sftp://bob@host"), "sftp://host");
        assert_eq!(strip_userinfo("smb://host/a@b"), "smb://host/a@b");
        assert_eq!(strip_userinfo("smb://host/share"), "smb://host/share");
    }

    #[test]
    fn record_network_history_never_stores_credentials() {
        let mut history = Vec::new();
        record_network_history(&mut history, "smb://bob:pw@host/share");
        assert_eq!(history, vec!["smb://host/share".to_string()]);
    }

    #[test]
    fn record_network_history_puts_the_new_address_first() {
        let mut history = vec!["sftp://a".to_string()];
        record_network_history(&mut history, "smb://b");
        assert_eq!(history, vec!["smb://b".to_string(), "sftp://a".to_string()]);
    }

    #[test]
    fn record_network_history_moves_a_repeated_address_to_front_without_duplicating() {
        let mut history = vec![
            "smb://a".to_string(),
            "sftp://b".to_string(),
            "ftp://c".to_string(),
        ];
        record_network_history(&mut history, "sftp://b");
        assert_eq!(
            history,
            vec![
                "sftp://b".to_string(),
                "smb://a".to_string(),
                "ftp://c".to_string()
            ]
        );
    }

    #[test]
    fn record_network_history_caps_at_the_limit() {
        let mut history: Vec<String> = (0..NETWORK_HISTORY_LIMIT)
            .map(|i| format!("smb://host{i}"))
            .collect();
        record_network_history(&mut history, "smb://newest");
        assert_eq!(history.len(), NETWORK_HISTORY_LIMIT);
        assert_eq!(history.first(), Some(&"smb://newest".to_string()));
        assert!(!history.contains(&format!("smb://host{}", NETWORK_HISTORY_LIMIT - 1)));
    }
}
