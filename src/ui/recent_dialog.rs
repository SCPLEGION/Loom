//! Recent Files dialog - lists files/folders opened recently across the
//! whole desktop, not just this app. Backed by `gtk::RecentManager`, the
//! standard freedesktop.org "recently used" tracker
//! (`~/.local/share/recently-used.xbel`) every GTK/Qt app on the system
//! shares - this app doesn't maintain its own separate recent-files list,
//! same reasoning `core::network_locations` gave for not tracking mounts
//! itself: the desktop is already the source of truth.

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;

// Recent files can accumulate into the thousands over a long-lived desktop
// session - capped so the dialog stays fast to build and scroll, same
// "no silent unbounded list" reasoning as `connect_server_dialog`'s history
// cap, just a much larger number since this is a read-heavy view, not a
// small quick-pick list.
const RECENT_ITEMS_LIMIT: usize = 100;

fn format_modified(item: &gtk::RecentInfo) -> String {
    chrono::DateTime::from_timestamp(item.modified().to_unix(), 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// Local, still-existing recent items, most recently used first. Items with
/// no local path (remote URIs GVfs doesn't have mounted right now) or that
/// no longer exist on disk are skipped - same "don't show something this
/// app can't act on" reasoning `core::network_locations` uses for mounts
/// with no resolvable local path.
fn local_recent_items() -> Vec<(gtk::RecentInfo, std::path::PathBuf)> {
    let manager = gtk::RecentManager::default();
    let mut items: Vec<(gtk::RecentInfo, std::path::PathBuf)> = manager
        .items()
        .into_iter()
        .filter(|item| item.exists())
        .filter_map(|item| {
            let path = gio::File::for_uri(&item.uri()).path()?;
            Some((item, path))
        })
        .collect();
    items.sort_by_key(|(item, _)| std::cmp::Reverse(item.modified().to_unix()));
    items.truncate(RECENT_ITEMS_LIMIT);
    items
}

fn refresh_recent(
    list_box: gtk::ListBox,
    empty_label: gtk::Label,
    header_bar: adw::HeaderBar,
    state: AppState,
    window: adw::Window,
) {
    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }

    let items = local_recent_items();
    header_bar.set_title_widget(Some(&adw::WindowTitle::new(
        "Recent",
        &format!(
            "{} item{}",
            items.len(),
            if items.len() == 1 { "" } else { "s" }
        ),
    )));
    empty_label.set_visible(items.is_empty());

    for (item, path) in items {
        let row = adw::ActionRow::builder()
            .title(item.display_name().to_string())
            .use_markup(false)
            .subtitle(format!(
                "{}  \u{2022}  {}",
                path.display(),
                format_modified(&item)
            ))
            .activatable(true)
            .build();

        let remove_button = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Remove from Recent")
            .css_classes(vec!["flat".to_string()])
            .build();
        let uri = item.uri().to_string();
        let list_box_for_remove = list_box.clone();
        let empty_label_for_remove = empty_label.clone();
        let header_bar_for_remove = header_bar.clone();
        let state_for_remove = state.clone();
        let window_for_remove = window.clone();
        remove_button.connect_clicked(move |_| {
            let _ = gtk::RecentManager::default().remove_item(&uri);
            refresh_recent(
                list_box_for_remove.clone(),
                empty_label_for_remove.clone(),
                header_bar_for_remove.clone(),
                state_for_remove.clone(),
                window_for_remove.clone(),
            );
        });
        row.add_suffix(&remove_button);

        let state_for_activate = state.clone();
        let path_for_activate = path.clone();
        let window_for_activate = window.clone();
        row.connect_activated(move |_| {
            if path_for_activate.is_dir() {
                state_for_activate.navigate_to(path_for_activate.clone());
                window_for_activate.close();
            } else {
                let _ = gio::AppInfo::launch_default_for_uri(
                    &gio::File::for_path(&path_for_activate).uri(),
                    None::<&gio::AppLaunchContext>,
                );
            }
        });

        list_box.append(&row);
    }
}

/// Opens the Recent Files dialog.
pub fn show_recent(parent: Option<&gtk::Window>, state: AppState) {
    let list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(vec!["boxed-list".to_string()])
        .margin_start(12)
        .margin_end(12)
        .margin_top(12)
        .margin_bottom(12)
        .build();
    let empty_label = gtk::Label::builder()
        .label("No recent files")
        .css_classes(vec!["dim-label".to_string()])
        .margin_top(24)
        .visible(false)
        .build();

    let list_container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    list_container.append(&list_box);
    list_container.append(&empty_label);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&list_container)
        .vexpand(true)
        .build();

    let clear_all_button = gtk::Button::builder()
        .label("Clear All")
        .css_classes(vec!["destructive-action".to_string()])
        .halign(gtk::Align::End)
        .margin_end(12)
        .margin_bottom(12)
        .margin_top(6)
        .build();

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content_box.append(&scrolled);
    content_box.append(&clear_all_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Recent", ""))
        .build();
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(520)
        .default_height(520)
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

    refresh_recent(
        list_box.clone(),
        empty_label.clone(),
        header_bar.clone(),
        state.clone(),
        window.clone(),
    );

    let list_box_for_clear = list_box.clone();
    let empty_label_for_clear = empty_label.clone();
    let header_bar_for_clear = header_bar.clone();
    let state_for_clear = state.clone();
    let window_for_clear = window.clone();
    clear_all_button.connect_clicked(move |button| {
        let window_for_confirm = button.root().and_downcast::<gtk::Window>();
        let list_box = list_box_for_clear.clone();
        let empty_label = empty_label_for_clear.clone();
        let header_bar = header_bar_for_clear.clone();
        let state = state_for_clear.clone();
        let window = window_for_clear.clone();
        crate::ui::dialogs::confirm(
            window_for_confirm.as_ref(),
            "Clear Recent Files?",
            "This clears the whole desktop's recently-used list, not just what's shown here - other apps track it too.",
            "Clear All",
            true,
            move || {
                let _ = gtk::RecentManager::default().purge_items();
                refresh_recent(list_box.clone(), empty_label.clone(), header_bar.clone(), state.clone(), window.clone());
            },
        );
    });

    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reads the real, live `~/.local/share/recently-used.xbel` on whatever
    // machine runs this test via `gtk::RecentManager` - not a fixture, so
    // this only asserts shape (no panics, sane filtering), not exact
    // content. `gtk::init()` is required (RecentManager asserts the main
    // thread is GTK-initialized) and needs a real display connection, so
    // this is a live/desktop-only check, not run in headless CI - same
    // opt-in spirit as the network_locations mount test, though this one
    // doesn't touch the network so it isn't `#[ignore]`d, just naturally
    // skipped wherever there's no display.
    //
    // Routed through `run_on_gtk_test_thread` rather than calling
    // `gtk::init()` directly: gtk4-rs hard-panics ("Attempted to initialize
    // GTK from two different threads") if any *other* OS thread in this
    // process - e.g. one of `plugins::lua_backend`'s own GTK-touching
    // tests, running via `cargo test`'s parallel harness - already
    // initialized GTK first. Funneling every GTK-touching test in the crate
    // through the same single shared worker thread avoids that race
    // entirely instead of just hoping it doesn't happen.
    #[test]
    fn local_recent_items_only_returns_existing_local_paths_with_resolvable_paths() {
        let ran = crate::plugins::registry::run_on_gtk_test_thread(|| {
            let items = local_recent_items();
            assert!(items.len() <= RECENT_ITEMS_LIMIT);
            for (_, path) in &items {
                assert!(
                    path.exists(),
                    "{path:?} should exist - local_recent_items filters on RecentInfo::exists()"
                );
            }
            // Sorted most-recently-modified first.
            for window in items.windows(2) {
                assert!(window[0].0.modified().to_unix() >= window[1].0.modified().to_unix());
            }
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }
}
