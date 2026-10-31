use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gio::prelude::*;
use gtk::prelude::*;

use crate::core::app_state::AppState;

fn icon_for_place(label: &str) -> &'static str {
    match label {
        "Home" => "user-home-symbolic",
        "Desktop" => "user-desktop-symbolic",
        "Documents" => "folder-documents-symbolic",
        "Downloads" => "folder-download-symbolic",
        "Pictures" => "folder-pictures-symbolic",
        "Music" => "folder-music-symbolic",
        "Videos" => "folder-videos-symbolic",
        "Filesystem" => "drive-harddisk-symbolic",
        _ => "folder-symbolic",
    }
}

/// (Re)builds the Drives section's rows from a fresh `lsblk` snapshot.
/// Called once when the sidebar is built and again every time
/// `gio::VolumeMonitor` reports a mount/volume change, so a plugged-in USB
/// drive (or one that's removed) shows up without the whole sidebar being
/// rebuilt. Updates `drive_paths`, which the list box's `row-activated`
/// handler (connected once, outside this function) reads by index.
fn populate_drives(
    heading: &gtk::Label,
    list_box: &gtk::ListBox,
    drive_paths: &Rc<RefCell<Vec<PathBuf>>>,
    state: &AppState,
) {
    while let Some(row) = list_box.first_child() {
        list_box.remove(&row);
    }

    let drives = crate::core::drives::list_mounted_drives();
    // Only shown at all when there's at least one mounted drive to list, so
    // an empty heading with nothing under it never appears - `set_visible`,
    // not conditionally appending, since this can now be re-run after the
    // heading/list box are already in the sidebar's container.
    heading.set_visible(!drives.is_empty());
    list_box.set_visible(!drives.is_empty());

    let mut paths = Vec::new();
    for drive in &drives {
        paths.push(drive.mount_point.clone());

        let row_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        let icon = gtk::Image::from_icon_name("drive-harddisk-symbolic");
        let row_label = gtk::Label::builder()
            .label(format!("{} ({})", drive.label, drive.mount_point.display()))
            .halign(gtk::Align::Start)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        row_box.append(&icon);
        row_box.append(&row_label);

        // Right-click: rename the drive's filesystem label via UDisks2
        // (AppState::rename_drive). Single available action, so this
        // opens the dialog directly rather than building a whole
        // gio::Menu/action-group context menu for one item.
        let right_click = gtk::GestureClick::new();
        right_click.set_button(3);
        let state_rename = state.clone();
        let device = drive.device.clone();
        // `Rc<RefCell<_>>`, not a plain `String`: opening the rename dialog
        // a second time must pre-fill the name the drive was just renamed
        // to, not the name this row was built with - the success callback
        // below writes the new name back into this same cell.
        let current_label: Rc<RefCell<String>> = Rc::new(RefCell::new(drive.label.clone()));
        let mount_point = drive.mount_point.clone();
        let row_label_for_rename = row_label.clone();
        right_click.connect_pressed(move |_, _, _, _| {
            let parent = state_rename.window();
            let state_submit = state_rename.clone();
            let device = device.clone();
            let mount_point = mount_point.clone();
            let row_label = row_label_for_rename.clone();
            let current_label_for_dialog = current_label.clone();
            let label_snapshot = current_label.borrow().clone();
            crate::ui::rename_drive_dialog::show_rename_drive_dialog(
                parent.as_ref(),
                &label_snapshot,
                move |new_label| {
                    let row_label = row_label.clone();
                    let mount_point = mount_point.clone();
                    let current_label_for_submit = current_label_for_dialog.clone();
                    state_submit.rename_drive(device.clone(), new_label.clone(), move || {
                        *current_label_for_submit.borrow_mut() = new_label.clone();
                        row_label.set_label(&format!("{new_label} ({})", mount_point.display()));
                    });
                },
            );
        });
        row_box.add_controller(right_click);

        list_box.append(&row_box);
    }
    *drive_paths.borrow_mut() = paths;
}

/// (Re)builds the Network section's rows from the live GVfs mount list, the
/// same "rebuildable in place" treatment as `populate_drives` above. The
/// trailing "Connect to Server..." row is rebuilt every time too (it's
/// cheap, and it keeps its index in sync with `network_paths.len()` without
/// any special-casing here).
fn populate_network(list_box: &gtk::ListBox, network_paths: &Rc<RefCell<Vec<PathBuf>>>) {
    while let Some(row) = list_box.first_child() {
        list_box.remove(&row);
    }

    let network_mounts = crate::core::network_locations::list_network_mounts();
    let mut paths = Vec::new();
    for mount in &network_mounts {
        paths.push(mount.path.clone());

        let row_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        row_box.append(&gtk::Image::from_icon_name("network-server-symbolic"));
        row_box.append(
            &gtk::Label::builder()
                .label(&mount.name)
                .halign(gtk::Align::Start)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build(),
        );
        list_box.append(&row_box);
    }

    let connect_row_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    connect_row_box.append(&gtk::Image::from_icon_name("list-add-symbolic"));
    connect_row_box.append(
        &gtk::Label::builder()
            .label("Connect to Server\u{2026}")
            .halign(gtk::Align::Start)
            .build(),
    );
    list_box.append(&connect_row_box);
    // Always the last row - index == network_paths.len() once every mounted
    // entry above it has an index into `network_paths`. Read back at
    // activation time (below) rather than captured here, since a
    // repopulation can change how many rows precede it.
    *network_paths.borrow_mut() = paths;
}

pub fn build_sidebar(state: AppState) -> gtk::ScrolledWindow {
    let mut places: Vec<(&'static str, std::path::PathBuf)> = Vec::new();

    if let Some(user_dirs) = directories::UserDirs::new() {
        places.push(("Home", user_dirs.home_dir().to_path_buf()));
        if let Some(dir) = user_dirs.desktop_dir() {
            places.push(("Desktop", dir.to_path_buf()));
        }
        if let Some(dir) = user_dirs.document_dir() {
            places.push(("Documents", dir.to_path_buf()));
        }
        if let Some(dir) = user_dirs.download_dir() {
            places.push(("Downloads", dir.to_path_buf()));
        }
        if let Some(dir) = user_dirs.picture_dir() {
            places.push(("Pictures", dir.to_path_buf()));
        }
        if let Some(dir) = user_dirs.audio_dir() {
            places.push(("Music", dir.to_path_buf()));
        }
        if let Some(dir) = user_dirs.video_dir() {
            places.push(("Videos", dir.to_path_buf()));
        }
    }
    places.push(("Filesystem", std::path::PathBuf::from("/")));

    let list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();

    let paths: Vec<std::path::PathBuf> = places.iter().map(|(_, path)| path.clone()).collect();

    for (label, _) in &places {
        let row_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        let icon = gtk::Image::from_icon_name(icon_for_place(label));
        let row_label = gtk::Label::builder()
            .label(*label)
            .halign(gtk::Align::Start)
            .build();
        row_box.append(&icon);
        row_box.append(&row_label);

        list_box.append(&row_box);
    }

    // Dropping files on a place moves them there (Ctrl: copies).
    let drop_paths = paths.clone();
    crate::ui::dnd::accept_file_drops_on_rows(&list_box, state.clone(), move |i| {
        drop_paths.get(i).cloned()
    });

    let state_places = state.clone();
    list_box.connect_row_activated(move |_, row| {
        let index = row.index();
        if index >= 0
            && let Some(path) = paths.get(index as usize)
        {
            state_places.navigate_to(path.clone());
        }
    });

    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    container.append(&list_box);

    // Auto-populated from `lsblk`, not user-managed like Bookmarks below -
    // `populate_drives` hides both the heading and the list itself when
    // nothing is mounted, so an empty heading with nothing under it never
    // appears, while leaving both live for a later repopulation to reveal.
    let drives_heading = gtk::Label::builder()
        .label("Drives")
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(12)
        .margin_bottom(4)
        .build();
    drives_heading.add_css_class("dim-label");

    let drives_list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();

    container.append(&drives_heading);
    container.append(&drives_list_box);

    let drive_paths: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    populate_drives(&drives_heading, &drives_list_box, &drive_paths, &state);

    let drop_drive_paths = drive_paths.clone();
    crate::ui::dnd::accept_file_drops_on_rows(&drives_list_box, state.clone(), move |i| {
        drop_drive_paths.borrow().get(i).cloned()
    });
    drives_list_box.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        drives_heading.upcast_ref()
    ])]);

    let state_drives = state.clone();
    let drive_paths_for_activate = drive_paths.clone();
    drives_list_box.connect_row_activated(move |_, row| {
        let index = row.index();
        if index >= 0
            && let Some(path) = drive_paths_for_activate.borrow().get(index as usize)
        {
            state_drives.navigate_to(path.clone());
        }
    });

    // Network: live GVfs mounts (smb://, sftp://, ...), same "auto-populated,
    // not user-managed" treatment as Drives above - plus a permanent
    // "Connect to Server..." row (not conditional on any mounts existing,
    // unlike the Drives heading) since it's the only way to create one.
    let network_heading = gtk::Label::builder()
        .label("Network")
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(12)
        .margin_bottom(4)
        .build();
    network_heading.add_css_class("dim-label");

    let network_list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();

    container.append(&network_heading);
    container.append(&network_list_box);
    network_list_box.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        network_heading.upcast_ref()
    ])]);

    let network_paths: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    populate_network(&network_list_box, &network_paths);

    let state_network = state.clone();
    let network_paths_for_activate = network_paths.clone();
    network_list_box.connect_row_activated(move |_, row| {
        let index = row.index();
        if index < 0 {
            return;
        }
        let connect_row_index = network_paths_for_activate.borrow().len() as i32;
        if index == connect_row_index {
            let parent = state_network.window();
            crate::ui::connect_server_dialog::show_connect_to_server(
                parent.as_ref(),
                state_network.clone(),
            );
        } else if let Some(path) = network_paths_for_activate.borrow().get(index as usize) {
            state_network.navigate_to(path.clone());
        }
    });

    // Refresh Drives and Network whenever the set of mounted volumes
    // changes - before this, both sections were built once from a single
    // snapshot taken when the sidebar was constructed, so a drive plugged
    // in (or a network share mounted) after that never appeared without
    // restarting the app.
    //
    // Weak refs to the widgets, not strong ones: `gio::VolumeMonitor::get()`
    // returns a process-wide singleton, and a strong-capturing handler
    // connected to it would keep every widget captured here alive for the
    // life of the process even if this sidebar were ever torn down. With
    // weak refs, a handler whose widgets have been destroyed just upgrades
    // to `None` and no-ops instead.
    let volume_monitor = gio::VolumeMonitor::get();
    // Double-braced so each invocation below is its own block: without it,
    // the `let drives_heading = drives_heading.downgrade();`-style shadowing
    // in one invocation would leak into the next (rebinding `drives_heading`
    // to a `WeakRef` for the rest of the function), breaking every
    // invocation after the first.
    let volume_handlers: std::rc::Rc<std::cell::RefCell<Vec<glib::SignalHandlerId>>> =
        Default::default();
    macro_rules! connect_volume_refresh {
        ($signal:ident) => {{
            let state_for_refresh = state.downgrade();
            let drives_heading = drives_heading.downgrade();
            let drives_list_box = drives_list_box.downgrade();
            let drive_paths = drive_paths.clone();
            let network_list_box = network_list_box.downgrade();
            let network_paths = network_paths.clone();
            let id = volume_monitor.$signal(move |_, _| {
                let Some(drives_heading) = drives_heading.upgrade() else {
                    return;
                };
                let Some(drives_list_box) = drives_list_box.upgrade() else {
                    return;
                };
                let Some(network_list_box) = network_list_box.upgrade() else {
                    return;
                };
                let Some(state_for_refresh) = state_for_refresh.upgrade() else {
                    return;
                };
                populate_drives(
                    &drives_heading,
                    &drives_list_box,
                    &drive_paths,
                    &state_for_refresh,
                );
                populate_network(&network_list_box, &network_paths);
            });
            volume_handlers.borrow_mut().push(id);
        }};
    }
    connect_volume_refresh!(connect_mount_added);
    connect_volume_refresh!(connect_mount_removed);
    connect_volume_refresh!(connect_mount_changed);
    connect_volume_refresh!(connect_volume_added);
    connect_volume_refresh!(connect_volume_removed);

    // The monitor is a process-wide singleton: when the sidebar goes away
    // (tab closed) its handlers must not stay connected to it.
    {
        let monitor = volume_monitor.clone();
        let handlers = volume_handlers.clone();
        container.connect_destroy(move |_| {
            for id in handlers.borrow_mut().drain(..) {
                monitor.disconnect(id);
            }
        });
    }

    // Keep the monitor itself alive for as long as this sidebar's container
    // does - a local `VolumeMonitor` value has no other owner once this
    // function returns, and letting it drop here would silently stop
    // delivering the signals just connected above.
    //
    // SAFETY: mirrors the qdata pattern already used for `"app-state"` in
    // `ui::window` - `VolumeMonitor` is `'static` and we never read this
    // back, only rely on the container dropping it when destroyed.
    unsafe {
        container.set_data("_volume-monitor", volume_monitor);
    }

    // Trash: a single static row, not part of `places` above - clicking it
    // opens the Trash dialog (`ui::trash_dialog`) rather than navigating
    // there, since trash contents aren't a real directory this app's
    // `fs_model::scan_directory` can list.
    let trash_row_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    trash_row_box.append(&gtk::Image::from_icon_name("user-trash-symbolic"));
    trash_row_box.append(
        &gtk::Label::builder()
            .label("Trash")
            .halign(gtk::Align::Start)
            .build(),
    );

    // Recent: same "opens a dialog, not a real directory" treatment as
    // Trash above - shares Trash's list_box rather than getting its own
    // heading, since both are single fixed rows.
    let recent_row_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    recent_row_box.append(&gtk::Image::from_icon_name("document-open-recent-symbolic"));
    recent_row_box.append(
        &gtk::Label::builder()
            .label("Recent")
            .halign(gtk::Align::Start)
            .build(),
    );

    let trash_list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .margin_top(4)
        .build();
    trash_list_box.append(&trash_row_box);
    trash_list_box.append(&recent_row_box);
    let state_places = state.clone();
    trash_list_box.connect_row_activated(move |_, row| {
        let parent = state_places.window();
        match row.index() {
            0 => crate::ui::trash_dialog::show_trash(parent.as_ref(), state_places.clone()),
            1 => crate::ui::recent_dialog::show_recent(parent.as_ref(), state_places.clone()),
            _ => {}
        }
    });
    container.append(&trash_list_box);

    let starred_heading = gtk::Label::builder()
        .label("Starred")
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(12)
        .margin_bottom(4)
        .build();
    starred_heading.add_css_class("dim-label");

    let starred_list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();

    container.append(&starred_heading);
    container.append(&starred_list_box);
    starred_list_box.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        starred_heading.upcast_ref()
    ])]);

    state.set_starred_list_box(&starred_list_box);
    state.refresh_starred();

    let bookmarks_heading = gtk::Label::builder()
        .label("Bookmarks")
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(12)
        .margin_bottom(4)
        .build();
    bookmarks_heading.add_css_class("dim-label");

    let bookmarks_list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();

    container.append(&bookmarks_heading);
    container.append(&bookmarks_list_box);
    bookmarks_list_box.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        bookmarks_heading.upcast_ref(),
    ])]);
    let state_bookmark_drop = state.clone();
    crate::ui::dnd::accept_file_drops_on_rows(&bookmarks_list_box, state.clone(), move |i| {
        state_bookmark_drop
            .bookmarks()
            .get(i)
            .map(|b| b.path.clone())
    });

    state.set_bookmarks_list_box(&bookmarks_list_box);
    state.refresh_bookmarks();

    gtk::ScrolledWindow::builder()
        .child(&container)
        .vexpand(true)
        .build()
}
