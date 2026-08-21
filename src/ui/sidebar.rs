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
    // only shown at all when there's at least one mounted drive to list, so
    // an empty heading with nothing under it never appears.
    let drives = crate::core::drives::list_mounted_drives();
    if !drives.is_empty() {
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

        let drive_paths: Vec<std::path::PathBuf> =
            drives.iter().map(|d| d.mount_point.clone()).collect();

        for drive in &drives {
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
            let current_label = drive.label.clone();
            let mount_point = drive.mount_point.clone();
            let row_label_for_rename = row_label.clone();
            right_click.connect_pressed(move |_, _, _, _| {
                let parent = state_rename.window();
                let state_submit = state_rename.clone();
                let device = device.clone();
                let mount_point = mount_point.clone();
                let row_label = row_label_for_rename.clone();
                crate::ui::rename_drive_dialog::show_rename_drive_dialog(
                    parent.as_ref(),
                    &current_label,
                    move |new_label| {
                        let row_label = row_label.clone();
                        let mount_point = mount_point.clone();
                        state_submit.rename_drive(device.clone(), new_label.clone(), move || {
                            row_label
                                .set_label(&format!("{new_label} ({})", mount_point.display()));
                        });
                    },
                );
            });
            row_box.add_controller(right_click);

            drives_list_box.append(&row_box);
        }

        let state_drives = state.clone();
        drives_list_box.connect_row_activated(move |_, row| {
            let index = row.index();
            if index >= 0
                && let Some(path) = drive_paths.get(index as usize)
            {
                state_drives.navigate_to(path.clone());
            }
        });

        container.append(&drives_heading);
        container.append(&drives_list_box);
    }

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

    let network_mounts = crate::core::network_locations::list_network_mounts();
    let network_list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();

    let network_paths: Vec<std::path::PathBuf> =
        network_mounts.iter().map(|m| m.path.clone()).collect();

    for mount in &network_mounts {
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
        network_list_box.append(&row_box);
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
    network_list_box.append(&connect_row_box);
    // Always the last row - index == network_paths.len() once every mounted
    // entry above it has an index into `network_paths`.
    let connect_row_index = network_paths.len() as i32;

    let state_network = state.clone();
    network_list_box.connect_row_activated(move |_, row| {
        let index = row.index();
        if index < 0 {
            return;
        }
        if index == connect_row_index {
            let parent = state_network.window();
            crate::ui::connect_server_dialog::show_connect_to_server(
                parent.as_ref(),
                state_network.clone(),
            );
        } else if let Some(path) = network_paths.get(index as usize) {
            state_network.navigate_to(path.clone());
        }
    });

    container.append(&network_heading);
    container.append(&network_list_box);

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

    state.set_bookmarks_list_box(&bookmarks_list_box);
    state.refresh_bookmarks();

    gtk::ScrolledWindow::builder()
        .child(&container)
        .width_request(180)
        .vexpand(true)
        .build()
}
