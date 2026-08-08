//! Bulk rename tool - Thunar's signature feature. Renames every currently
//! selected file/folder in one operation, with a live preview and two
//! modes: literal find & replace across the full name, or sequential
//! numbering with a `{n}` placeholder. Renames execute as a single
//! undoable batch via `AppState::bulk_rename` / `UndoOp::Batch`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;

use crate::core::app_state::AppState;

#[derive(Clone)]
enum RenameMode {
    FindReplace {
        find: String,
        replace: String,
    },
    Numbering {
        pattern: String,
        start: u32,
        padding: u32,
    },
}

/// Computes each path's proposed new file name (not full path - the caller
/// joins it back onto the parent dir before renaming). Pure function, no
/// I/O, so the preview can recompute on every keystroke.
fn compute_new_names(paths: &[PathBuf], mode: &RenameMode) -> Vec<String> {
    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let old_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match mode {
                RenameMode::FindReplace { find, replace } => {
                    if find.is_empty() {
                        old_name
                    } else {
                        old_name.replace(find.as_str(), replace.as_str())
                    }
                }
                RenameMode::Numbering {
                    pattern,
                    start,
                    padding,
                } => {
                    let number = format!(
                        "{:0width$}",
                        start + index as u32,
                        width = *padding as usize
                    );
                    let stem_pattern = if pattern.contains("{n}") {
                        pattern.replace("{n}", &number)
                    } else {
                        format!("{pattern}{number}")
                    };
                    match path.extension().and_then(|e| e.to_str()) {
                        Some(ext) if !ext.is_empty() => format!("{stem_pattern}.{ext}"),
                        _ => stem_pattern,
                    }
                }
            }
        })
        .collect()
}

/// Validates a proposed rename batch: no empty names, no two selected
/// files mapping to the same new name, and no collision with an existing
/// file in the same directory that isn't itself one of the renamed items
/// (accounts for e.g. swapping/rotating names within the selection).
/// Returns `Err(message)` describing the first problem found, or `Ok(())`.
fn validate(paths: &[PathBuf], new_names: &[String]) -> Result<(), String> {
    use std::collections::HashSet;

    if new_names.iter().any(|n| n.trim().is_empty()) {
        return Err("New names cannot be empty".to_string());
    }

    let mut seen = HashSet::new();
    for name in new_names {
        if !seen.insert(name.as_str()) {
            return Err(format!("Duplicate new name: \"{name}\""));
        }
    }

    let originals: HashSet<&Path> = paths.iter().map(|p| p.as_path()).collect();
    for (path, new_name) in paths.iter().zip(new_names) {
        let Some(parent) = path.parent() else {
            continue;
        };
        let candidate = parent.join(new_name);
        if candidate != *path && candidate.exists() && !originals.contains(candidate.as_path()) {
            return Err(format!("\"{new_name}\" already exists"));
        }
    }

    Ok(())
}

fn make_preview_row(old_name: &str, new_name: &str, unchanged: bool) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(old_name)
        .subtitle(if unchanged {
            "(unchanged)".to_string()
        } else {
            format!("\u{2192} {new_name}")
        })
        .build();
    if unchanged {
        row.add_css_class("dim-label");
    }
    row
}

fn clear_listbox(list_box: &gtk::ListBox) {
    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }
}

/// Opens the bulk rename dialog for the currently selected files/folders.
/// No-op if nothing is selected.
pub fn show_bulk_rename(parent: Option<&gtk::Window>, state: AppState) {
    let paths = state.selected_paths();
    if paths.is_empty() {
        return;
    }

    let mode_dropdown = gtk::DropDown::from_strings(&["Find & Replace", "Numbering"]);
    mode_dropdown.set_margin_top(8);
    mode_dropdown.set_margin_start(8);
    mode_dropdown.set_margin_end(8);

    // --- Find & Replace controls ---
    let find_entry = gtk::Entry::builder()
        .placeholder_text("Find")
        .hexpand(true)
        .build();
    let replace_entry = gtk::Entry::builder()
        .placeholder_text("Replace with")
        .hexpand(true)
        .build();
    let find_replace_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_start(8)
        .margin_end(8)
        .margin_top(8)
        .build();
    find_replace_box.append(&find_entry);
    find_replace_box.append(&replace_entry);

    // --- Numbering controls ---
    let pattern_entry = gtk::Entry::builder()
        .placeholder_text("Pattern, e.g. Photo_{n}")
        .text("{n}")
        .hexpand(true)
        .build();
    let start_spin = gtk::SpinButton::with_range(0.0, 999999.0, 1.0);
    start_spin.set_value(1.0);
    let padding_spin = gtk::SpinButton::with_range(1.0, 10.0, 1.0);
    padding_spin.set_value(2.0);
    let numbering_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_start(8)
        .margin_end(8)
        .margin_top(8)
        .build();
    numbering_box.append(&pattern_entry);
    numbering_box.append(&gtk::Label::new(Some("Start:")));
    numbering_box.append(&start_spin);
    numbering_box.append(&gtk::Label::new(Some("Digits:")));
    numbering_box.append(&padding_spin);
    numbering_box.set_visible(false);

    {
        let find_replace_box = find_replace_box.clone();
        let numbering_box = numbering_box.clone();
        mode_dropdown.connect_selected_notify(move |dropdown| {
            let is_numbering = dropdown.selected() == 1;
            find_replace_box.set_visible(!is_numbering);
            numbering_box.set_visible(is_numbering);
        });
    }

    let status_label = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(4)
        .css_classes(vec!["error".to_string()])
        .visible(false)
        .build();

    let preview_listbox = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(vec!["boxed-list".to_string()])
        .margin_start(8)
        .margin_end(8)
        .margin_top(8)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&preview_listbox)
        .build();

    let rename_button = gtk::Button::builder()
        .label("Rename")
        .css_classes(vec!["suggested-action".to_string()])
        .margin_top(8)
        .margin_bottom(8)
        .margin_end(8)
        .halign(gtk::Align::End)
        .build();

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content_box.append(&mode_dropdown);
    content_box.append(&find_replace_box);
    content_box.append(&numbering_box);
    content_box.append(&status_label);
    content_box.append(&scrolled);
    content_box.append(&rename_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(
            "Bulk Rename",
            &format!(
                "{} item{}",
                paths.len(),
                if paths.len() == 1 { "" } else { "s" }
            ),
        ))
        .build();
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(560)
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

    // Recomputes the preview + validity from current control values.
    // `pending_names` holds the last computed batch so the Rename click
    // handler doesn't need to recompute mid-edit.
    let pending_names: Rc<RefCell<Option<Vec<String>>>> = Rc::new(RefCell::new(None));

    let update_preview = {
        let paths = paths.clone();
        let mode_dropdown = mode_dropdown.clone();
        let find_entry = find_entry.clone();
        let replace_entry = replace_entry.clone();
        let pattern_entry = pattern_entry.clone();
        let start_spin = start_spin.clone();
        let padding_spin = padding_spin.clone();
        let preview_listbox = preview_listbox.clone();
        let status_label = status_label.clone();
        let rename_button = rename_button.clone();
        let pending_names = pending_names.clone();
        move || {
            let mode = if mode_dropdown.selected() == 1 {
                RenameMode::Numbering {
                    pattern: pattern_entry.text().to_string(),
                    start: start_spin.value() as u32,
                    padding: padding_spin.value() as u32,
                }
            } else {
                RenameMode::FindReplace {
                    find: find_entry.text().to_string(),
                    replace: replace_entry.text().to_string(),
                }
            };

            let new_names = compute_new_names(&paths, &mode);

            clear_listbox(&preview_listbox);
            for (path, new_name) in paths.iter().zip(&new_names) {
                let old_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let unchanged = &old_name == new_name;
                preview_listbox.append(&make_preview_row(&old_name, new_name, unchanged));
            }

            match validate(&paths, &new_names) {
                Ok(()) => {
                    status_label.set_visible(false);
                    let any_change = paths.iter().zip(&new_names).any(|(p, n)| {
                        p.file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_default()
                            != *n
                    });
                    rename_button.set_sensitive(any_change);
                    *pending_names.borrow_mut() = Some(new_names);
                }
                Err(msg) => {
                    status_label.set_label(&msg);
                    status_label.set_visible(true);
                    rename_button.set_sensitive(false);
                    *pending_names.borrow_mut() = None;
                }
            }
        }
    };

    update_preview();

    for entry in [&find_entry, &replace_entry, &pattern_entry] {
        let update_preview = update_preview.clone();
        entry.connect_changed(move |_| update_preview());
    }
    {
        let update_preview = update_preview.clone();
        mode_dropdown.connect_selected_notify(move |_| update_preview());
    }
    {
        let update_preview = update_preview.clone();
        start_spin.connect_value_changed(move |_| update_preview());
    }
    {
        let update_preview = update_preview.clone();
        padding_spin.connect_value_changed(move |_| update_preview());
    }

    let window_rename = window.clone();
    rename_button.connect_clicked(move |_| {
        let Some(new_names) = pending_names.borrow().clone() else {
            return;
        };
        let renames: Vec<(PathBuf, PathBuf)> = paths
            .iter()
            .zip(new_names)
            .filter_map(|(path, new_name)| {
                let old_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if old_name == new_name {
                    return None;
                }
                let parent = path.parent()?;
                Some((path.clone(), parent.join(new_name)))
            })
            .collect();
        state.bulk_rename(renames);
        window_rename.close();
    });

    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "filemanager_bulk_rename_test_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn find_replace_substitutes_across_full_name() {
        let paths = vec![
            PathBuf::from("/x/IMG_001.jpg"),
            PathBuf::from("/x/IMG_002.jpg"),
        ];
        let mode = RenameMode::FindReplace {
            find: "IMG".to_string(),
            replace: "Photo".to_string(),
        };
        let names = compute_new_names(&paths, &mode);
        assert_eq!(names, vec!["Photo_001.jpg", "Photo_002.jpg"]);
    }

    #[test]
    fn find_replace_with_empty_find_is_a_no_op() {
        let paths = vec![PathBuf::from("/x/a.txt")];
        let mode = RenameMode::FindReplace {
            find: String::new(),
            replace: "X".to_string(),
        };
        let names = compute_new_names(&paths, &mode);
        // An empty `find` must never trigger Rust's "insert between every
        // character" `str::replace("", ...)` behavior - that would turn
        // "a.txt" into "XaX.XtXxXtX" instead of leaving it untouched.
        assert_eq!(names, vec!["a.txt"]);
    }

    #[test]
    fn numbering_applies_sequential_padded_numbers_and_keeps_extension() {
        let paths = vec![
            PathBuf::from("/x/a.jpg"),
            PathBuf::from("/x/b.jpg"),
            PathBuf::from("/x/c.jpg"),
        ];
        let mode = RenameMode::Numbering {
            pattern: "vacation_{n}".to_string(),
            start: 1,
            padding: 3,
        };
        let names = compute_new_names(&paths, &mode);
        assert_eq!(
            names,
            vec!["vacation_001.jpg", "vacation_002.jpg", "vacation_003.jpg"]
        );
    }

    #[test]
    fn numbering_without_placeholder_appends_number() {
        let paths = vec![PathBuf::from("/x/a.txt"), PathBuf::from("/x/b.txt")];
        let mode = RenameMode::Numbering {
            pattern: "file".to_string(),
            start: 5,
            padding: 2,
        };
        let names = compute_new_names(&paths, &mode);
        assert_eq!(names, vec!["file05.txt", "file06.txt"]);
    }

    #[test]
    fn numbering_on_extensionless_file_has_no_trailing_dot() {
        let paths = vec![PathBuf::from("/x/README")];
        let mode = RenameMode::Numbering {
            pattern: "doc_{n}".to_string(),
            start: 1,
            padding: 1,
        };
        let names = compute_new_names(&paths, &mode);
        assert_eq!(names, vec!["doc_1"]);
    }

    #[test]
    fn validate_rejects_empty_name() {
        let paths = vec![PathBuf::from("/x/a.txt")];
        let names = vec![String::new()];
        assert!(validate(&paths, &names).is_err());
    }

    #[test]
    fn validate_rejects_duplicate_new_names() {
        let paths = vec![PathBuf::from("/x/a.txt"), PathBuf::from("/x/b.txt")];
        let names = vec!["same.txt".to_string(), "same.txt".to_string()];
        assert!(validate(&paths, &names).is_err());
    }

    #[test]
    fn validate_rejects_collision_with_unselected_existing_file() {
        let dir = scratch_dir("collision");
        let selected = dir.join("a.txt");
        let existing = dir.join("taken.txt");
        std::fs::write(&selected, b"a").unwrap();
        std::fs::write(&existing, b"already here").unwrap();

        let paths = vec![selected];
        let names = vec!["taken.txt".to_string()];
        assert!(validate(&paths, &names).is_err());
    }

    #[test]
    fn validate_allows_unchanged_names_and_swaps_within_selection() {
        let dir = scratch_dir("swap");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();

        // Renaming a -> b.txt and b -> a.txt (a swap) must not be flagged as
        // a collision just because both target names already exist on disk
        // - they exist as the *other* file being renamed in this same batch.
        let paths = vec![a, b];
        let names = vec!["b.txt".to_string(), "a.txt".to_string()];
        assert!(validate(&paths, &names).is_ok());
    }
}
