//! Single source of truth for every keyboard accelerator: `register` installs
//! them on the application and `build_dialog` renders the same table in the
//! F1 shortcuts dialog, so the two can never drift apart.

use gtk::prelude::*;
use libadwaita as adw;

/// (detailed action name, accelerators, human description, section).
pub type Shortcut = (
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static str,
);

/// Section display order in the dialog.
const SECTIONS: &[&str] = &[
    "Navigation",
    "Tabs",
    "Files",
    "Selection",
    "View",
    "Search & Tools",
];

pub const SHORTCUTS: &[Shortcut] = &[
    ("app.new-tab", &["<Ctrl>t"], "New tab", "Tabs"),
    ("app.close-tab", &["<Ctrl>w"], "Close tab", "Tabs"),
    (
        "app.reopen-closed-tab",
        &["<Ctrl><Shift>t"],
        "Reopen closed tab",
        "Tabs",
    ),
    (
        "app.next-tab",
        &["<Ctrl>Tab", "<Ctrl>Page_Down", "<Ctrl>KP_Page_Down"],
        "Next tab",
        "Tabs",
    ),
    (
        "app.prev-tab",
        &[
            "<Ctrl><Shift>Tab",
            "<Ctrl><Shift>ISO_Left_Tab",
            "<Ctrl>Page_Up",
            "<Ctrl>KP_Page_Up",
        ],
        "Previous tab",
        "Tabs",
    ),
    (
        "app.goto-tab(1)",
        &["<Alt>1"],
        "Jump to tab 1–8 (Alt+9: last tab)",
        "Tabs",
    ),
    ("app.goto-tab(2)", &["<Alt>2"], "Jump to tab 2", "Tabs"),
    ("app.goto-tab(3)", &["<Alt>3"], "Jump to tab 3", "Tabs"),
    ("app.goto-tab(4)", &["<Alt>4"], "Jump to tab 4", "Tabs"),
    ("app.goto-tab(5)", &["<Alt>5"], "Jump to tab 5", "Tabs"),
    ("app.goto-tab(6)", &["<Alt>6"], "Jump to tab 6", "Tabs"),
    ("app.goto-tab(7)", &["<Alt>7"], "Jump to tab 7", "Tabs"),
    ("app.goto-tab(8)", &["<Alt>8"], "Jump to tab 8", "Tabs"),
    ("app.goto-tab(9)", &["<Alt>9"], "Jump to last tab", "Tabs"),
    ("win.go-back", &["<Alt>Left"], "Back", "Navigation"),
    ("win.go-forward", &["<Alt>Right"], "Forward", "Navigation"),
    ("win.go-up", &["<Alt>Up"], "Up one folder", "Navigation"),
    ("win.go-home", &["<Alt>Home"], "Home folder", "Navigation"),
    (
        "win.focus-location",
        &["<Ctrl>l"],
        "Edit location",
        "Navigation",
    ),
    (
        "win.add-bookmark",
        &["<Ctrl>d"],
        "Bookmark this folder",
        "Navigation",
    ),
    ("win.new-folder", &["<Ctrl><Shift>n"], "New folder", "Files"),
    ("win.new-file", &["<Ctrl><Alt>n"], "New file", "Files"),
    ("win.duplicate", &["<Ctrl><Shift>d"], "Duplicate", "Files"),
    ("win.copy-path", &["<Ctrl><Shift>c"], "Copy path", "Files"),
    ("win.rename", &["F2"], "Rename", "Files"),
    ("win.bulk-rename", &["<Ctrl>F2"], "Bulk rename", "Files"),
    ("win.delete", &["Delete"], "Move to trash", "Files"),
    (
        "win.delete-permanent",
        &["<Shift>Delete"],
        "Delete permanently",
        "Files",
    ),
    ("win.copy", &["<Ctrl>c"], "Copy", "Files"),
    ("win.cut", &["<Ctrl>x"], "Cut", "Files"),
    ("win.paste", &["<Ctrl>v"], "Paste", "Files"),
    ("win.undo", &["<Ctrl>z"], "Undo", "Files"),
    ("win.redo", &["<Ctrl><Shift>z", "<Ctrl>y"], "Redo", "Files"),
    ("win.properties", &["<Alt>Return"], "Properties", "Files"),
    ("win.select-all", &["<Ctrl>a"], "Select all", "Selection"),
    (
        "win.select-pattern",
        &["<Ctrl>s"],
        "Select by pattern",
        "Selection",
    ),
    (
        "win.invert-selection",
        &["<Ctrl><Shift>i"],
        "Invert selection",
        "Selection",
    ),
    (
        "win.clear-selection",
        &["Escape"],
        "Clear selection",
        "Selection",
    ),
    ("win.view-mode::list", &["<Ctrl>1"], "List view", "View"),
    ("win.view-mode::grid", &["<Ctrl>2"], "Grid view", "View"),
    ("win.toggle-sidebar", &["F9"], "Toggle sidebar", "View"),
    ("win.show-preview", &["F3"], "Toggle preview pane", "View"),
    ("win.show-hidden", &["<Ctrl>h"], "Show hidden files", "View"),
    ("win.refresh", &["F5"], "Refresh", "View"),
    (
        "win.zoom-in",
        &["<Ctrl>plus", "<Ctrl>equal", "<Ctrl>KP_Add"],
        "Zoom in",
        "View",
    ),
    (
        "win.zoom-out",
        &["<Ctrl>minus", "<Ctrl>KP_Subtract"],
        "Zoom out",
        "View",
    ),
    (
        "win.zoom-reset",
        &["<Ctrl>0", "<Ctrl>KP_0"],
        "Reset zoom",
        "View",
    ),
    (
        "win.filter",
        &["<Ctrl>f"],
        "Filter this folder",
        "Search & Tools",
    ),
    (
        "win.quick-open",
        &["<Ctrl>k"],
        "Quick open",
        "Search & Tools",
    ),
    (
        "win.open-terminal",
        &["F4"],
        "Open terminal here",
        "Search & Tools",
    ),
    (
        "win.open-settings",
        &["<Ctrl>comma"],
        "Settings",
        "Search & Tools",
    ),
    (
        "app.show-shortcuts",
        &["F1", "<Ctrl>question", "<Ctrl><Shift>slash"],
        "Keyboard shortcuts",
        "Search & Tools",
    ),
];

/// Installs every accelerator in `SHORTCUTS`. Idempotent.
pub fn register(app: &adw::Application) {
    for (action, accels, _, _) in SHORTCUTS {
        app.set_accels_for_action(action, accels);
    }
}

/// Builds the Keyboard Shortcuts dialog from `SHORTCUTS`.
pub fn build_dialog() -> adw::ShortcutsDialog {
    let dialog = adw::ShortcutsDialog::new();
    for section_title in SECTIONS {
        let section = adw::ShortcutsSection::new(Some(section_title));
        for (action, accels, title, _) in SHORTCUTS.iter().filter(|s| s.3 == *section_title) {
            // The nine Alt+N entries collapse into one row (the first).
            if action.starts_with("app.goto-tab(") && *action != "app.goto-tab(1)" {
                continue;
            }
            section.add(adw::ShortcutsItem::new(title, &accels.join(" ")));
        }
        dialog.add(section);
    }
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_action_has_an_accel_and_no_accel_is_duplicated() {
        let mut actions = HashSet::new();
        let mut accels = HashSet::new();
        for (action, keys, title, section) in SHORTCUTS {
            assert!(!keys.is_empty(), "{action} has no accelerator");
            assert!(!title.is_empty());
            assert!(SECTIONS.contains(section), "unknown section {section}");
            assert!(actions.insert(*action), "duplicate action {action}");
            for key in *keys {
                assert!(accels.insert(*key), "accelerator {key} bound twice");
            }
        }
    }
}
