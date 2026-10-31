use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;
use crate::core::index_db::ConfigMatch;

const DEBOUNCE_MS: u64 = 150;
const MAX_PATH_RESULTS: usize = 50;
const MAX_CONFIG_RESULTS: usize = 20;

/// Plain folder/file icon lookup - deliberately simpler than
/// `file_view.rs`'s `name_factory` (no `infer` magic-byte sniffing fallback):
/// quick-open results are a transient list, not the primary file view, so a
/// best-effort icon from the filename/extension alone is enough.
fn row_icon(path: &Path) -> gtk::Image {
    if path.is_dir() {
        gtk::Image::from_icon_name("folder-symbolic")
    } else {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (content_type, _uncertain) = gio::content_type_guess(Some(&name), None::<&[u8]>);
        let icon = gio::content_type_get_symbolic_icon(&content_type);
        gtk::Image::from_gicon(&icon)
    }
}

fn make_path_row(path: &Path) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(path.display().to_string())
        .use_markup(false)
        .activatable(true)
        .build();
    row.add_prefix(&row_icon(path));
    row
}

fn make_config_row(m: &ConfigMatch) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(m.path.display().to_string())
        .use_markup(false)
        .subtitle(format!("line {}: {}", m.line_number, m.snippet))
        .activatable(true)
        .build();
    row.add_prefix(&row_icon(&m.path));
    row
}

fn clear_listbox(list_box: &gtk::ListBox) {
    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }
}

/// Opens a small, focused fuzzy-path + config-content search window. Not a
/// full `adw::PreferencesWindow` (see `properties_dialog.rs`'s simpler
/// window-shell pattern, followed here instead of `settings_dialog.rs`'s
/// heavier one): a plain `adw::Window` + `adw::HeaderBar` + `adw::ToolbarView`.
pub fn show_quick_open(parent: Option<&gtk::Window>, state: AppState) {
    let search_entry = gtk::SearchEntry::builder()
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();

    let files_heading = gtk::Label::builder()
        .label("Files & Folders")
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(8)
        .css_classes(vec!["heading".to_string()])
        .visible(false)
        .build();
    let files_listbox = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(vec!["boxed-list".to_string()])
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .build();

    let config_heading = gtk::Label::builder()
        .label("Config Matches")
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_top(12)
        .css_classes(vec!["heading".to_string()])
        .visible(false)
        .build();
    let config_listbox = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(vec!["boxed-list".to_string()])
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(8)
        .build();

    let results_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    results_box.append(&files_heading);
    results_box.append(&files_listbox);
    results_box.append(&config_heading);
    results_box.append(&config_listbox);

    let scrolled = gtk::ScrolledWindow::builder()
        .child(&results_box)
        .vexpand(true)
        .hexpand(true)
        .build();

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content_box.append(&search_entry);
    content_box.append(&scrolled);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Quick Open", ""))
        .build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(640)
        .default_height(480)
        .modal(true)
        .content(&toolbar_view)
        .build();
    window.set_transient_for(parent);

    // Escape closes the window - no existing window-level Escape-to-close
    // pattern elsewhere in this codebase (win.clear-selection binds Escape
    // to the main window's selection instead), so a plain key controller
    // scoped to this window is the simplest correct approach.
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

    // Parallel index vecs so a ListBox row-activated (index-based, same
    // pattern as `AppState::set_bookmarks_list_box`) can look up the target
    // path for the row that was clicked.
    let file_paths: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    let config_paths: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));

    {
        let state = state.clone();
        let window = window.clone();
        let file_paths = file_paths.clone();
        files_listbox.connect_row_activated(move |_, row| {
            let index = row.index();
            if index < 0 {
                return;
            }
            if let Some(path) = file_paths.borrow().get(index as usize).cloned() {
                state.navigate_and_select(path);
                window.close();
            }
        });
    }
    {
        let state = state.clone();
        let window = window.clone();
        let config_paths = config_paths.clone();
        config_listbox.connect_row_activated(move |_, row| {
            let index = row.index();
            if index < 0 {
                return;
            }
            if let Some(path) = config_paths.borrow().get(index as usize).cloned() {
                state.navigate_and_select(path);
                window.close();
            }
        });
    }

    // Debounced search: only the *last* keystroke's scheduled timeout is
    // allowed to actually fire - every new keystroke cancels the previous
    // pending one first.
    let pending_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    // Bumped on every search (including the clear-on-empty-query path); the
    // synchronous config-content results and the async path-search callback
    // both check it before applying themselves, so a slow, superseded
    // background fuzzy search can't clobber a newer query's results - last
    // query to *start* wins, not last to *finish*.
    let generation: Rc<Cell<u64>> = Rc::new(Cell::new(0));

    {
        let state = state.clone();
        let files_heading = files_heading.clone();
        let files_listbox = files_listbox.clone();
        let config_heading = config_heading.clone();
        let config_listbox = config_listbox.clone();
        let file_paths = file_paths.clone();
        let config_paths = config_paths.clone();
        let pending_source = pending_source.clone();
        let generation = generation.clone();

        search_entry.connect_search_changed(move |entry| {
            generation.set(generation.get() + 1);
            let my_generation = generation.get();

            if let Some(source) = pending_source.borrow_mut().take() {
                source.remove();
            }

            let query = entry.text().to_string();

            if query.trim().is_empty() {
                clear_listbox(&files_listbox);
                clear_listbox(&config_listbox);
                files_heading.set_visible(false);
                config_heading.set_visible(false);
                file_paths.borrow_mut().clear();
                config_paths.borrow_mut().clear();
                return;
            }

            let state = state.clone();
            let files_heading = files_heading.clone();
            let files_listbox = files_listbox.clone();
            let config_heading = config_heading.clone();
            let config_listbox = config_listbox.clone();
            let file_paths = file_paths.clone();
            let config_paths = config_paths.clone();
            let pending_source_inner = pending_source.clone();
            let generation_inner = generation.clone();

            let source_id = glib::source::timeout_add_local_once(
                std::time::Duration::from_millis(DEBOUNCE_MS),
                move || {
                    *pending_source_inner.borrow_mut() = None;

                    // Defensive: pending_source cancellation already prevents
                    // a stale timeout from firing in practice, but check the
                    // generation here too for consistency with the async path
                    // search below.
                    if generation_inner.get() != my_generation {
                        return;
                    }

                    // Config content search: synchronous main-thread rusqlite
                    // call per the Core phase's IndexDb threading contract.
                    let config_results = state.search_config_content(&query, MAX_CONFIG_RESULTS);
                    clear_listbox(&config_listbox);
                    config_paths.borrow_mut().clear();
                    if config_results.is_empty() {
                        config_heading.set_visible(false);
                    } else {
                        config_heading.set_visible(true);
                        for m in &config_results {
                            config_listbox.append(&make_config_row(m));
                            config_paths.borrow_mut().push(m.path.clone());
                        }
                    }

                    // Fuzzy path search: runs in the background (spawn_blocking
                    // inside AppState::search_quick_open), results arrive here
                    // asynchronously via the on_results callback.
                    let files_heading = files_heading.clone();
                    let files_listbox = files_listbox.clone();
                    let file_paths = file_paths.clone();
                    let generation_async = generation_inner.clone();
                    state.search_quick_open(query.clone(), MAX_PATH_RESULTS, move |paths| {
                        // A newer search has since superseded this one -
                        // discard the stale results instead of clobbering
                        // whatever a faster, more recent query already showed.
                        if generation_async.get() != my_generation {
                            return;
                        }
                        clear_listbox(&files_listbox);
                        file_paths.borrow_mut().clear();
                        if paths.is_empty() {
                            files_heading.set_visible(false);
                        } else {
                            files_heading.set_visible(true);
                            for path in &paths {
                                files_listbox.append(&make_path_row(path));
                                file_paths.borrow_mut().push(path.clone());
                            }
                        }
                    });
                },
            );

            *pending_source.borrow_mut() = Some(source_id);
        });
    }

    // Enter in the search entry activates the first file result, falling
    // back to the first config-content match if there are no file results -
    // mirrors what clicking the first row would do (see the
    // files_listbox/config_listbox connect_row_activated blocks above).
    {
        let state = state.clone();
        let window = window.clone();
        let file_paths = file_paths.clone();
        let config_paths = config_paths.clone();
        search_entry.connect_activate(move |_| {
            let target = file_paths
                .borrow()
                .first()
                .cloned()
                .or_else(|| config_paths.borrow().first().cloned());
            if let Some(path) = target {
                state.navigate_and_select(path);
                window.close();
            }
        });
    }

    // Down arrow in the search entry moves focus into the first result row -
    // keyboard-only users need a way to move from the search entry into the
    // result list without a mouse.
    {
        let files_listbox = files_listbox.clone();
        let config_listbox = config_listbox.clone();
        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gtk::gdk::Key::Down {
                let first_row = files_listbox
                    .row_at_index(0)
                    .or_else(|| config_listbox.row_at_index(0));
                if let Some(row) = first_row {
                    row.grab_focus();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        search_entry.add_controller(key_controller);
    }

    window.present();
    search_entry.grab_focus();
}
