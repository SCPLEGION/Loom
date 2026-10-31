use gtk::prelude::*;
use libadwaita as adw;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::core::checksum::{self, Algorithm, Checksums};
use crate::core::folder_size::{self, Tally, format_count};
use crate::core::fs_model::{FileEntry, format_size, permissions_string};

fn add_row(grid: &gtk::Grid, row: i32, field: &str, value: &str) -> gtk::Label {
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
    value_label
}

fn format_time(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time)
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn copy_to_clipboard(widget: &impl IsA<gtk::Widget>, text: &str) {
    widget.clipboard().set_text(text);
}

/// "1,234 items, 5.6 GB" for a live tally.
fn tally_text(tally: &Tally) -> String {
    let items = tally.items();
    format!(
        "{} {}, {}",
        format_count(items),
        if items == 1 { "item" } else { "items" },
        format_size(tally.bytes())
    )
}

/// Starts a recursive measure of `paths` off the main thread and keeps
/// `label` up to date: `"<prefix>1,234 items, 5.6 GB (calculating\u{2026})"`
/// refreshed every ~200 ms, then the final figure. Returns the tally so the
/// caller can cancel it when the dialog closes.
fn start_measure(label: &gtk::Label, paths: Vec<PathBuf>) -> Arc<Tally> {
    let tally = Tally::new();
    label.set_label("Calculating\u{2026}");

    let (sender, receiver) = async_channel::unbounded::<()>();
    let tally_task = tally.clone();
    crate::core::runtime::RUNTIME.spawn(async move {
        let _ =
            tokio::task::spawn_blocking(move || folder_size::measure(&paths, &tally_task)).await;
        let _ = sender.send(()).await;
    });

    // Counters are polled rather than pushed: a walk touches tens of
    // thousands of directories and a message per directory would cost more
    // than the walk.
    let done = Rc::new(Cell::new(false));
    {
        let label = label.clone();
        let tally = tally.clone();
        let done = done.clone();
        glib::source::timeout_add_local(std::time::Duration::from_millis(200), move || {
            if done.get() || tally.is_cancelled() {
                return glib::ControlFlow::Break;
            }
            label.set_label(&format!("{} (calculating\u{2026})", tally_text(&tally)));
            glib::ControlFlow::Continue
        });
    }
    {
        let label = label.clone();
        let tally = tally.clone();
        glib::MainContext::default().spawn_local(async move {
            let _ = receiver.recv().await;
            done.set(true);
            if !tally.is_cancelled() {
                label.set_label(&tally_text(&tally));
            }
        });
    }
    tally
}

/// Selectable monospace value + copy button, one line per digest.
fn digest_row(name: &str) -> (gtk::Box, gtk::Label) {
    let row = gtk::Box::builder().spacing(8).build();
    let name_label = gtk::Label::builder()
        .label(name)
        .width_chars(8)
        .xalign(0.0)
        .valign(gtk::Align::Start)
        .css_classes(vec!["dim-label".to_string()])
        .build();
    let value = gtk::Label::builder()
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::Char)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(vec!["monospace".to_string()])
        .build();
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy to clipboard")
        .valign(gtk::Align::Start)
        .css_classes(vec!["flat".to_string()])
        .build();
    {
        let value = value.clone();
        copy.connect_clicked(move |button| copy_to_clipboard(button, &value.label()));
    }
    row.append(&name_label);
    row.append(&value);
    row.append(&copy);
    (row, value)
}

/// "Checksums" group for a regular file: Calculate button, SHA-256/MD5 rows
/// and a paste-to-verify entry. Returns the widget plus the cancel flag the
/// dialog raises on close.
fn build_checksums_section(path: PathBuf) -> (gtk::Widget, Arc<AtomicBool>) {
    let cancel = Arc::new(AtomicBool::new(false));
    let computed: Rc<RefCell<Option<Checksums>>> = Rc::new(RefCell::new(None));

    let heading = gtk::Label::builder()
        .label("Checksums")
        .halign(gtk::Align::Start)
        .css_classes(vec!["heading".to_string()])
        .build();
    let calc_button = gtk::Button::builder()
        .label("Calculate")
        .halign(gtk::Align::Start)
        .build();
    let status = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .visible(false)
        .css_classes(vec!["dim-label".to_string()])
        .build();
    let (sha_row, sha_value) = digest_row("SHA-256");
    let (md5_row, md5_value) = digest_row("MD5");
    sha_row.set_visible(false);
    md5_row.set_visible(false);

    let verify_entry = gtk::Entry::builder()
        .placeholder_text("Verify\u{2026} paste an expected MD5 or SHA-256")
        .sensitive(false)
        .build();
    let verify_result = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .visible(false)
        .build();

    let refresh_verify = {
        let computed = computed.clone();
        let verify_entry = verify_entry.clone();
        let verify_result = verify_result.clone();
        Rc::new(move || {
            let text = verify_entry.text();
            verify_result.remove_css_class("success");
            verify_result.remove_css_class("error");
            if text.trim().is_empty() {
                verify_result.set_visible(false);
                return;
            }
            let outcome = computed
                .borrow()
                .as_ref()
                .and_then(|c| checksum::verify(&text, c));
            match outcome {
                Some((algo, true)) => {
                    let name = if algo == Algorithm::Md5 {
                        "MD5"
                    } else {
                        "SHA-256"
                    };
                    verify_result.add_css_class("success");
                    verify_result.set_label(&format!("\u{2713} {name} match"));
                }
                Some((algo, false)) => {
                    let name = if algo == Algorithm::Md5 {
                        "MD5"
                    } else {
                        "SHA-256"
                    };
                    verify_result.add_css_class("error");
                    verify_result.set_label(&format!("\u{2717} {name} mismatch"));
                }
                None => {
                    verify_result.add_css_class("error");
                    verify_result.set_label("\u{2717} Not a 32-digit MD5 or 64-digit SHA-256 hash");
                }
            }
            verify_result.set_visible(true);
        })
    };
    {
        let refresh_verify = refresh_verify.clone();
        verify_entry.connect_changed(move |_| refresh_verify());
    }

    {
        let cancel = cancel.clone();
        let status = status.clone();
        let computed = computed.clone();
        let verify_entry = verify_entry.clone();
        let refresh_verify = refresh_verify.clone();
        let (sha_row, md5_row) = (sha_row.clone(), md5_row.clone());
        let (sha_value, md5_value) = (sha_value.clone(), md5_value.clone());
        calc_button.connect_clicked(move |button| {
            button.set_sensitive(false);
            status.remove_css_class("error");
            status.set_label("Calculating\u{2026}");
            status.set_visible(true);

            let (sender, receiver) =
                async_channel::unbounded::<std::io::Result<Option<Checksums>>>();
            let path = path.clone();
            let cancel = cancel.clone();
            crate::core::runtime::RUNTIME.spawn(async move {
                let result =
                    tokio::task::spawn_blocking(move || checksum::hash_file(&path, &cancel))
                        .await
                        .unwrap_or_else(|e| Err(std::io::Error::other(e)));
                let _ = sender.send(result).await;
            });

            let button = button.clone();
            let status = status.clone();
            let computed = computed.clone();
            let verify_entry = verify_entry.clone();
            let refresh_verify = refresh_verify.clone();
            let sha_row = sha_row.clone();
            let md5_row = md5_row.clone();
            let sha_value = sha_value.clone();
            let md5_value = md5_value.clone();
            glib::MainContext::default().spawn_local(async move {
                let Ok(result) = receiver.recv().await else {
                    return;
                };
                match result {
                    Ok(Some(sums)) => {
                        sha_value.set_label(&sums.sha256);
                        md5_value.set_label(&sums.md5);
                        sha_row.set_visible(true);
                        md5_row.set_visible(true);
                        status.set_visible(false);
                        *computed.borrow_mut() = Some(sums);
                        verify_entry.set_sensitive(true);
                        refresh_verify();
                        button.set_label("Recalculate");
                    }
                    // Cancelled because the dialog closed: nothing to show.
                    Ok(None) => {}
                    Err(err) => {
                        status.add_css_class("error");
                        status.set_label(&format!("Failed: {err}"));
                    }
                }
                button.set_sensitive(true);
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
    container.append(&heading);
    container.append(&calc_button);
    container.append(&status);
    container.append(&sha_row);
    container.append(&md5_row);
    container.append(&verify_entry);
    container.append(&verify_result);
    (container.upcast::<gtk::Widget>(), cancel)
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
    let grid = gtk::Grid::builder()
        .row_spacing(6)
        .column_spacing(16)
        .build();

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
            // Keep setuid/setgid/sticky, which the checkboxes don't expose.
            let mut new_mode = mode & 0o7000;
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

/// Wraps `content_box` in the standard Properties window and presents it.
/// `on_close` runs when the window closes (used to cancel background work).
fn present_window(
    parent: Option<&gtk::Window>,
    content_box: &gtk::Box,
    on_close: impl Fn() + 'static,
) {
    let scrolled = gtk::ScrolledWindow::builder()
        .child(content_box)
        .vexpand(true)
        .build();

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Properties", ""))
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&scrolled));

    let window = adw::Window::builder()
        .default_width(460)
        .default_height(560)
        .modal(true)
        .content(&toolbar_view)
        .build();
    window.set_transient_for(parent);
    window.connect_close_request(move |_| {
        on_close();
        glib::Propagation::Proceed
    });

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

fn new_grid() -> gtk::Grid {
    gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(16)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build()
}

/// Summary for several selected items: count, recursive total size (async,
/// like a folder's) and the folder they share.
pub fn show_properties_multi(parent: Option<&gtk::Window>, paths: &[PathBuf]) {
    let grid = new_grid();
    let location = folder_size::common_parent(paths)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "\u{2014}".to_string());

    let mut row = 0;
    add_row(
        &grid,
        row,
        "Selection",
        &format!("{} items selected", format_count(paths.len() as u64)),
    );
    row += 1;
    add_row(&grid, row, "Location", &location);
    row += 1;
    let total_label = add_row(&grid, row, "Total size", "");
    let tally = start_measure(&total_label, paths.to_vec());

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content_box.append(&grid);
    present_window(parent, &content_box, move || tally.cancel());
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

    let dash = || "\u{2014}".to_string();
    let modified_text = modified.map(format_time).unwrap_or_else(dash);

    let metadata = std::fs::metadata(&path).ok();
    let link_target = std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.file_type().is_symlink())
        .and_then(|_| std::fs::read_link(&path).ok());
    let created_text = metadata
        .as_ref()
        .and_then(|m| m.created().ok())
        .map(format_time);
    let accessed_text = metadata
        .as_ref()
        .and_then(|m| m.accessed().ok())
        .map(format_time);
    let mode = metadata
        .as_ref()
        .map(|m| m.permissions().mode())
        .unwrap_or(0);
    let permissions_text = metadata
        .as_ref()
        .map(|m| permissions_string(m.permissions().mode()))
        .unwrap_or_else(dash);

    let grid = new_grid();
    let mut row = 0;
    add_row(&grid, row, "Name", &name);
    row += 1;

    // Location with a Copy Path button (copies the item's full path).
    let location_label = add_row(&grid, row, "Location", &location);
    location_label.set_hexpand(true);
    let copy_path = gtk::Button::builder()
        .label("Copy Path")
        .tooltip_text("Copy the full path to the clipboard")
        .valign(gtk::Align::Start)
        .css_classes(vec!["flat".to_string()])
        .build();
    {
        let full = path.display().to_string();
        copy_path.connect_clicked(move |button| copy_to_clipboard(button, &full));
    }
    grid.attach(&copy_path, 2, row, 1, 1);
    row += 1;

    if let Some(target) = &link_target {
        add_row(&grid, row, "Link target", &target.display().to_string());
        row += 1;
    }
    add_row(&grid, row, "Type", &type_text);
    row += 1;
    if !is_dir && let Some((width, height)) = image_dimensions(&path) {
        add_row(
            &grid,
            row,
            "Dimensions",
            &format!("{width} \u{d7} {height} px"),
        );
        row += 1;
    }
    add_row(&grid, row, "Size", &size_text);
    row += 1;

    // A symlink to a folder is not walked: the walker never follows links,
    // and the target's contents aren't this item's contents.
    let mut tally = None;
    if is_dir && link_target.is_none() {
        let contents = add_row(&grid, row, "Contents", "");
        tally = Some(start_measure(&contents, vec![path.clone()]));
        row += 1;
    }
    if let Some(created) = &created_text {
        add_row(&grid, row, "Created", created);
        row += 1;
    }
    add_row(&grid, row, "Modified", &modified_text);
    row += 1;
    if let Some(accessed) = &accessed_text {
        add_row(&grid, row, "Accessed", accessed);
        row += 1;
    }
    add_row(&grid, row, "Permissions", &permissions_text);

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content_box.append(&grid);

    let mut hash_cancel = None;
    if !is_dir && metadata.as_ref().is_some_and(|m| m.is_file()) {
        let (section, cancel) = build_checksums_section(path.clone());
        content_box.append(&section);
        hash_cancel = Some(cancel);
    }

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

    present_window(parent, &content_box, move || {
        if let Some(tally) = &tally {
            tally.cancel();
        }
        if let Some(cancel) = &hash_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
}

/// Pixel size of an image, read from its header only (no decode), so it is
/// cheap enough for the main thread.
fn image_dimensions(path: &Path) -> Option<(i32, i32)> {
    gtk::gdk_pixbuf::Pixbuf::file_info(path).map(|(_, w, h)| (w, h))
}
