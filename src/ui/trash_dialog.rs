//! Trash dialog - lists everything currently trashed, with per-item
//! Restore and a single "Empty Trash" action. Complements the existing
//! delete-to-trash + undo flow (`AppState::delete_selected`/`undo`): this
//! is where a user goes once the "Undo" toast has already timed out.

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;

/// `time_deleted` is seconds since the Unix epoch (negative on some
/// platforms without the crate's `chrono` feature, per its own doc note) -
/// only formats it when it parses to a sane local time, otherwise omits it
/// rather than showing a nonsense date.
fn format_deleted_time(item: &trash::TrashItem) -> Option<String> {
    if item.time_deleted <= 0 {
        return None;
    }
    chrono::DateTime::from_timestamp(item.time_deleted, 0).map(|dt| {
        dt.with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
}

/// (Re)loads the trash listing into `list_box` and updates `header_bar`'s
/// subtitle/`empty_label`'s visibility to match. Each row's Restore button
/// calls this same function again on success, so the list is always
/// refetched from the real trash state rather than hand-patched - simpler
/// to reason about, and correct even if something else (another app)
/// changed the trash in the meantime.
fn refresh_trash(list_box: gtk::ListBox, empty_label: gtk::Label, header_bar: adw::HeaderBar) {
    let (sender, receiver) = async_channel::unbounded::<Result<Vec<trash::TrashItem>, String>>();
    crate::core::runtime::RUNTIME.spawn(async move {
        let result = crate::core::file_ops::list_trash()
            .await
            .map_err(|e| e.to_string());
        let _ = sender.send(result).await;
    });

    glib::MainContext::default().spawn_local(async move {
        let Ok(result) = receiver.recv().await else {
            return;
        };
        while let Some(child) = list_box.first_child() {
            list_box.remove(&child);
        }
        let items = match result {
            Ok(items) => items,
            Err(err) => {
                empty_label.set_label(&format!("Failed to read trash: {err}"));
                empty_label.set_visible(true);
                return;
            }
        };

        header_bar.set_title_widget(Some(&adw::WindowTitle::new(
            "Trash",
            &format!(
                "{} item{}",
                items.len(),
                if items.len() == 1 { "" } else { "s" }
            ),
        )));
        empty_label.set_label("Trash is empty");
        empty_label.set_visible(items.is_empty());

        for item in items {
            let subtitle = match format_deleted_time(&item) {
                Some(deleted) => {
                    format!(
                        "{}  \u{2022}  deleted {}",
                        item.original_path().display(),
                        deleted
                    )
                }
                None => item.original_path().display().to_string(),
            };
            let row = adw::ActionRow::builder()
                .title(item.name.to_string_lossy().into_owned())
                .subtitle(subtitle)
                .build();

            let delete_button = gtk::Button::builder()
                .icon_name("user-trash-full-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text("Delete Permanently")
                .css_classes(vec!["flat".to_string()])
                .build();
            let item_for_delete = item.clone();
            let list_box_for_delete = list_box.clone();
            let empty_label_for_delete = empty_label.clone();
            let header_bar_for_delete = header_bar.clone();
            delete_button.connect_clicked(move |button| {
                button.set_sensitive(false);
                let (sender, receiver) = async_channel::unbounded::<Result<(), String>>();
                let item = item_for_delete.clone();
                crate::core::runtime::RUNTIME.spawn(async move {
                    let result = crate::core::file_ops::purge_trash_items(vec![item])
                        .await
                        .map_err(|e| e.to_string());
                    let _ = sender.send(result).await;
                });
                let list_box = list_box_for_delete.clone();
                let empty_label = empty_label_for_delete.clone();
                let header_bar = header_bar_for_delete.clone();
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(Ok(())) = receiver.recv().await {
                        refresh_trash(list_box, empty_label, header_bar);
                    }
                });
            });

            let restore_button = gtk::Button::builder()
                .icon_name("edit-undo-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text("Restore")
                .css_classes(vec!["flat".to_string()])
                .build();
            let list_box_for_restore = list_box.clone();
            let empty_label_for_restore = empty_label.clone();
            let header_bar_for_restore = header_bar.clone();
            restore_button.connect_clicked(move |button| {
                button.set_sensitive(false);
                let (sender, receiver) = async_channel::unbounded::<Result<(), String>>();
                let item = item.clone();
                crate::core::runtime::RUNTIME.spawn(async move {
                    let result = crate::core::file_ops::restore_from_trash(vec![item])
                        .await
                        .map_err(|e| e.to_string());
                    let _ = sender.send(result).await;
                });
                let list_box = list_box_for_restore.clone();
                let empty_label = empty_label_for_restore.clone();
                let header_bar = header_bar_for_restore.clone();
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(Ok(())) = receiver.recv().await {
                        refresh_trash(list_box, empty_label, header_bar);
                    }
                });
            });
            // Added in this order (not the order each button was built
            // above) so Restore - the safe, reversible action - sits
            // closer to the title than the destructive Delete Permanently
            // button: `add_suffix` packs left-to-right in call order.
            row.add_suffix(&restore_button);
            row.add_suffix(&delete_button);

            list_box.append(&row);
        }
    });
}

/// Opens the Trash dialog.
pub fn show_trash(parent: Option<&gtk::Window>, state: AppState) {
    let list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(vec!["boxed-list".to_string()])
        .margin_start(12)
        .margin_end(12)
        .margin_top(12)
        .margin_bottom(12)
        .build();
    let empty_label = gtk::Label::builder()
        .label("Trash is empty")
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

    let empty_trash_button = gtk::Button::builder()
        .label("Empty Trash")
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
    content_box.append(&empty_trash_button);

    let header_bar = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Trash", ""))
        .build();
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&content_box));

    let window = adw::Window::builder()
        .default_width(480)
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

    refresh_trash(list_box.clone(), empty_label.clone(), header_bar.clone());

    empty_trash_button.connect_clicked(move |_| {
        let window_for_confirm = state.window();
        let list_box = list_box.clone();
        let empty_label = empty_label.clone();
        let header_bar = header_bar.clone();
        crate::ui::dialogs::confirm(
            window_for_confirm.as_ref(),
            "Empty Trash?",
            "This will permanently delete everything in the trash. This action cannot be undone.",
            "Empty Trash",
            true,
            move || {
                let (sender, receiver) = async_channel::unbounded::<Result<usize, String>>();
                crate::core::runtime::RUNTIME.spawn(async move {
                    let result = crate::core::file_ops::empty_trash()
                        .await
                        .map_err(|e| e.to_string());
                    let _ = sender.send(result).await;
                });
                let list_box = list_box.clone();
                let empty_label = empty_label.clone();
                let header_bar = header_bar.clone();
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(Ok(_count)) = receiver.recv().await {
                        refresh_trash(list_box, empty_label, header_bar);
                    }
                });
            },
        );
    });

    window.present();
}
