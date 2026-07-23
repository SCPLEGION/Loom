//! "Open With" dialog - lets the user pick a specific installed application
//! to open a file with, instead of always launching the content-type
//! default (the only option elsewhere in this app, via
//! `gio::AppInfo::launch_default_for_uri`). A custom `ListBox`-based picker
//! rather than `GtkAppChooserDialog`, which has been deprecated since GTK
//! 4.10 - this avoids adding a new deprecation warning on top of the
//! pre-existing `PreferencesWindow` ones, and matches this app's own
//! dialog styling (same shell pattern as `quick_open.rs`/`bulk_rename_dialog.rs`).

use std::path::PathBuf;

use gio::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

fn app_row(app_info: &gio::AppInfo) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(app_info.name())
        .activatable(true)
        .build();
    if let Some(icon) = app_info.icon() {
        let image = gtk::Image::from_gicon(&icon);
        image.set_icon_size(gtk::IconSize::Large);
        row.add_prefix(&image);
    }
    row
}

/// Opens a picker of every installed application registered for `path`'s
/// content type, and launches whichever one the user activates. No-op if
/// no applications are registered for that type - the caller's regular
/// double-click/Enter path already covers "just use the default".
pub fn show_open_with(parent: Option<&gtk::Window>, path: PathBuf) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (content_type, _uncertain) = gio::content_type_guess(Some(&name), None::<&[u8]>);
    let apps = gio::AppInfo::all_for_type(&content_type);
    if apps.is_empty() {
        return;
    }

    let listbox = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(vec!["boxed-list".to_string()])
        .margin_start(8)
        .margin_end(8)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    for app_info in &apps {
        listbox.append(&app_row(app_info));
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&listbox)
        .build();

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Open With", &name))
        .build();
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&scrolled));

    let window = adw::Window::builder()
        .default_width(360)
        .default_height(420)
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

    let window_activate = window.clone();
    listbox.connect_row_activated(move |_, row| {
        let index = row.index();
        if index < 0 {
            return;
        }
        if let Some(app_info) = apps.get(index as usize) {
            let file = gio::File::for_path(&path);
            if let Err(err) = app_info.launch(&[file], None::<&gio::AppLaunchContext>) {
                tracing::warn!("failed to launch {:?}: {}", app_info.name(), err);
            }
        }
        window_activate.close();
    });

    window.present();
}
