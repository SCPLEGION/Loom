use gtk::prelude::*;
use libadwaita as adw;

use crate::core::fs_model::{format_size, FileEntry};

fn permissions_string(mode: u32) -> String {
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    bits.iter()
        .map(|(mask, ch)| if mode & mask != 0 { *ch } else { '-' })
        .collect()
}

fn add_row(grid: &gtk::Grid, row: i32, field: &str, value: &str) {
    let field_label = gtk::Label::builder()
        .label(field)
        .halign(gtk::Align::Start)
        .css_classes(vec!["dim-label".to_string()])
        .build();
    let value_label = gtk::Label::builder()
        .label(value)
        .halign(gtk::Align::Start)
        .wrap(true)
        .build();
    grid.attach(&field_label, 0, row, 1, 1);
    grid.attach(&value_label, 1, row, 1, 1);
}

// Read bit, Write bit, Execute bit for a `(row, col)` cell, where rows are
// Read/Write/Execute and columns are Owner/Group/Other - matches the
// `permissions_string` bit order above.
const PERMISSION_BITS: [[u32; 3]; 3] = [
    [0o400, 0o040, 0o004], // Read
    [0o200, 0o020, 0o002], // Write
    [0o100, 0o010, 0o001], // Execute
];

/// Builds a 3x3 owner/group/other x read/write/execute checkbox grid plus
/// an Apply button, seeded from `mode`. Self-contained (no `AppState`
/// dependency, unlike most file-mutating UI in this app) - `chmod` isn't
/// part of the undo/redo system this session added for move/copy/rename/
/// delete, so feedback is just an inline status label in the dialog
/// itself rather than a toast.
fn build_permissions_editor(path: std::path::PathBuf, mode: u32, is_dir: bool) -> gtk::Widget {
    let grid = gtk::Grid::builder().row_spacing(6).column_spacing(16).build();

    for (col, header) in ["Owner", "Group", "Other"].iter().enumerate() {
        let label = gtk::Label::builder()
            .label(*header)
            .css_classes(vec!["dim-label".to_string()])
            .build();
        grid.attach(&label, (col + 1) as i32, 0, 1, 1);
    }

    let mut checkboxes: Vec<Vec<gtk::CheckButton>> = Vec::new();
    for (row, row_label) in ["Read", "Write", "Execute"].iter().enumerate() {
        let label = gtk::Label::builder()
            .label(*row_label)
            .halign(gtk::Align::Start)
            .css_classes(vec!["dim-label".to_string()])
            .build();
        grid.attach(&label, 0, (row + 1) as i32, 1, 1);

        let mut row_checks = Vec::new();
        for (col, bit) in PERMISSION_BITS[row].iter().enumerate() {
            let check = gtk::CheckButton::new();
            check.set_active(mode & bit != 0);
            grid.attach(&check, (col + 1) as i32, (row + 1) as i32, 1, 1);
            row_checks.push(check);
        }
        checkboxes.push(row_checks);
    }

    // Only meaningful (and only shown) for a directory - matches Thunar's
    // and Nautilus's own "apply to enclosed files" option. Unchecked by
    // default: recursively rewriting every descendant's permissions is a
    // much bigger, harder-to-undo action than the single-item default, so
    // it should never be an accidental click.
    let recursive_check = gtk::CheckButton::builder()
        .label("Apply permissions to enclosed files")
        .visible(is_dir)
        .build();

    let status_label = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .visible(false)
        .css_classes(vec!["dim-label".to_string()])
        .build();

    let apply_button = gtk::Button::builder()
        .label("Apply Permissions")
        .halign(gtk::Align::Start)
        .margin_top(4)
        .build();
    {
        let checkboxes = checkboxes.clone();
        let status_label = status_label.clone();
        let recursive_check = recursive_check.clone();
        apply_button.connect_clicked(move |_| {
            let mut new_mode = 0u32;
            for (row, row_checks) in checkboxes.iter().enumerate() {
                for (col, check) in row_checks.iter().enumerate() {
                    if check.is_active() {
                        new_mode |= PERMISSION_BITS[row][col];
                    }
                }
            }
            let recursive = is_dir && recursive_check.is_active();

            let (sender, receiver) = async_channel::unbounded::<std::io::Result<()>>();
            let path_for_task = path.clone();
            crate::core::runtime::RUNTIME.spawn(async move {
                let result = if recursive {
                    crate::core::file_ops::set_permissions_recursive(path_for_task, new_mode).await
                } else {
                    crate::core::file_ops::set_permissions(path_for_task, new_mode).await
                };
                let _ = sender.send(result).await;
            });

            let status_label = status_label.clone();
            glib::MainContext::default().spawn_local(async move {
                if let Ok(result) = receiver.recv().await {
                    match result {
                        Ok(()) => {
                            status_label.remove_css_class("error");
                            status_label.set_label(if recursive {
                                "Permissions updated for this folder and everything in it"
                            } else {
                                "Permissions updated"
                            });
                        }
                        Err(err) => {
                            status_label.add_css_class("error");
                            status_label.set_label(&format!("Failed: {err}"));
                        }
                    }
                    status_label.set_visible(true);
                }
            });
        });
    }

    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_start(16)
        .margin_end(16)
        .margin_bottom(16)
        .build();
    container.append(&grid);
    if is_dir {
        container.append(&recursive_check);
    }
    container.append(&apply_button);
    container.append(&status_label);
    container.upcast::<gtk::Widget>()
}

pub fn show_properties(parent: Option<&gtk::Window>, entry: &FileEntry) {
    use std::os::unix::fs::PermissionsExt;

    let name = entry.name.clone();
    let path = entry.path.clone();
    let is_dir = entry.is_dir;
    let size = entry.size;
    let modified = entry.modified;

    let location = path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "\u{2014}".to_string());

    let type_text = if is_dir {
        "Folder".to_string()
    } else {
        let (content_type, _uncertain) = gio::content_type_guess(Some(&name), None::<&[u8]>);
        let description = gio::content_type_get_description(&content_type);
        if description.is_empty() {
            content_type.to_string()
        } else {
            description.to_string()
        }
    };

    let size_text = if is_dir {
        "\u{2014}".to_string()
    } else {
        format_size(size)
    };

    let modified_text = modified
        .map(|modified| {
            chrono::DateTime::<chrono::Utc>::from(modified)
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "\u{2014}".to_string());

    let metadata = std::fs::metadata(&path).ok();
    let mode = metadata.as_ref().map(|m| m.permissions().mode()).unwrap_or(0);
    let permissions_text = metadata
        .as_ref()
        .map(|m| permissions_string(m.permissions().mode()))
        .unwrap_or_else(|| "\u{2014}".to_string());

    let grid = gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(16)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    add_row(&grid, 0, "Name", &name);
    add_row(&grid, 1, "Location", &location);
    add_row(&grid, 2, "Type", &type_text);
    add_row(&grid, 3, "Size", &size_text);
    add_row(&grid, 4, "Modified", &modified_text);
    add_row(&grid, 5, "Permissions", &permissions_text);

    let content_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
    content_box.append(&grid);
    if metadata.is_some() {
        let permissions_heading = gtk::Label::builder()
            .label("Edit Permissions")
            .halign(gtk::Align::Start)
            .margin_start(16)
            .margin_bottom(4)
            .css_classes(vec!["heading".to_string()])
            .build();
        content_box.append(&permissions_heading);
        content_box.append(&build_permissions_editor(path.clone(), mode, is_dir));
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&content_box)
        .vexpand(true)
        .build();

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Properties", ""))
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&scrolled));

    let window = adw::Window::builder()
        .default_width(380)
        .default_height(480)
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

    window.present();
}
