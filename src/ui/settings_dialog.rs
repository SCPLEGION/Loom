// `adw::PreferencesWindow` (and its builder/`add` methods, used throughout
// this file) is deprecated since libadwaita 1.6 in favor of
// `adw::PreferencesDialog`, which has a different presentation model
// (dialog overlay vs. top-level window) and builder surface. Migrating is
// a real, behavior-affecting refactor, out of scope for a lint-only
// cleanup — suppressed here rather than worked around.
#![allow(deprecated)]

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;
use crate::core::config::{ConfigStore, MatchKind};

/// Debounce for re-running the (potentially expensive, whole-filesystem-walk)
/// index build after an indexing setting changes. Mirrors the debounce
/// pattern used for quick-open search-as-you-type (see ui/quick_open.rs),
/// but longer since this triggers a full background index rebuild rather
/// than an in-memory fuzzy match, and a text `Entry`/`SpinRow` can emit
/// several change notifications in quick succession.
const INDEX_REBUILD_DEBOUNCE_MS: u64 = 500;

/// Cancels any previously scheduled rebuild in `pending` and schedules a new
/// one, so only the *last* setting change within the debounce window
/// actually triggers a background index walk.
fn schedule_index_rebuild(pending: &Rc<RefCell<Option<glib::SourceId>>>, state: &AppState) {
    if let Some(source) = pending.borrow_mut().take() {
        source.remove();
    }
    let pending_inner = pending.clone();
    let state = state.clone();
    let source_id = glib::source::timeout_add_local_once(
        std::time::Duration::from_millis(INDEX_REBUILD_DEBOUNCE_MS),
        move || {
            *pending_inner.borrow_mut() = None;
            state.build_index_now();
        },
    );
    *pending.borrow_mut() = Some(source_id);
}

/// Rebuilds `rules_group`'s rows from `config`'s current category rules.
/// A plain (non-closure) fn so the Edit/Delete row callbacks - which need
/// to call this again after they mutate config - don't have to define a
/// self-referential closure; they just call this fn by name.
fn refresh_rules(
    rules_group: &adw::PreferencesGroup,
    rows: &Rc<RefCell<Vec<adw::ActionRow>>>,
    config: &Rc<ConfigStore>,
    state: &AppState,
    parent_window: &adw::PreferencesWindow,
) {
    for row in rows.borrow_mut().drain(..) {
        rules_group.remove(&row);
    }

    let mut rules = config.snapshot().category_rules.clone();
    rules.sort_by_key(|r| r.order);

    for rule in rules {
        let match_summary = match &rule.match_kind {
            MatchKind::Extensions(exts) => exts.join(", "),
            MatchKind::MimePrefixes(prefixes) => prefixes.join(", "),
        };
        let subtitle = if rule.target_subfolder.is_empty() {
            match_summary
        } else {
            format!("{} \u{00b7} {}/", match_summary, rule.target_subfolder)
        };

        let row = adw::ActionRow::builder()
            .title(rule.name.clone())
            .subtitle(subtitle)
            .build();

        let edit_button = gtk::Button::from_icon_name("document-edit-symbolic");
        edit_button.add_css_class("flat");
        edit_button.set_tooltip_text(Some("Edit Rule"));
        {
            let config = config.clone();
            let state = state.clone();
            let rules_group = rules_group.clone();
            let rows = rows.clone();
            let parent_window = parent_window.clone();
            let rule = rule.clone();
            edit_button.connect_clicked(move |_| {
                let config = config.clone();
                let state = state.clone();
                let rules_group = rules_group.clone();
                let rows = rows.clone();
                let parent_window = parent_window.clone();
                let rule = rule.clone();
                crate::ui::category_rule_dialog::edit_rule(
                    Some(&parent_window.clone().upcast::<gtk::Window>()),
                    config.clone(),
                    Some(rule),
                    move || {
                        refresh_rules(&rules_group, &rows, &config, &state, &parent_window);
                    },
                );
            });
        }

        let delete_button = gtk::Button::from_icon_name("user-trash-symbolic");
        delete_button.add_css_class("flat");
        delete_button.set_tooltip_text(Some("Delete Rule"));
        {
            let config = config.clone();
            let state = state.clone();
            let rules_group = rules_group.clone();
            let rows = rows.clone();
            let parent_window = parent_window.clone();
            let rule_id = rule.id;
            delete_button.connect_clicked(move |_| {
                config.update(|c| c.category_rules.retain(|r| r.id != rule_id));
                refresh_rules(&rules_group, &rows, &config, &state, &parent_window);
            });
        }

        row.add_suffix(&edit_button);
        row.add_suffix(&delete_button);

        rules_group.add(&row);
        rows.borrow_mut().push(row);
    }
}

/// Rebuilds `actions_group`'s rows from `config`'s current custom actions.
/// Same "plain fn, not a closure, so Edit/Delete callbacks can call it by
/// name after mutating config" shape as `refresh_rules` above.
fn refresh_custom_actions(
    actions_group: &adw::PreferencesGroup,
    rows: &Rc<RefCell<Vec<adw::ActionRow>>>,
    config: &Rc<ConfigStore>,
    parent_window: &adw::PreferencesWindow,
) {
    for row in rows.borrow_mut().drain(..) {
        actions_group.remove(&row);
    }

    let mut actions = config.snapshot().custom_actions.clone();
    actions.sort_by_key(|a| a.order);

    for action in actions {
        let subtitle = if action.enabled {
            action.command.clone()
        } else {
            format!("Disabled \u{2014} {}", action.command)
        };
        let row = adw::ActionRow::builder()
            .title(action.name.clone())
            .subtitle(subtitle)
            .build();

        let edit_button = gtk::Button::from_icon_name("document-edit-symbolic");
        edit_button.add_css_class("flat");
        edit_button.set_tooltip_text(Some("Edit Action"));
        {
            let config = config.clone();
            let actions_group = actions_group.clone();
            let rows = rows.clone();
            let parent_window = parent_window.clone();
            let action = action.clone();
            edit_button.connect_clicked(move |_| {
                let config = config.clone();
                let actions_group = actions_group.clone();
                let rows = rows.clone();
                let parent_window = parent_window.clone();
                let action = action.clone();
                crate::ui::custom_action_dialog::edit_action(
                    Some(&parent_window.clone().upcast::<gtk::Window>()),
                    config.clone(),
                    Some(action),
                    move || {
                        refresh_custom_actions(&actions_group, &rows, &config, &parent_window);
                    },
                );
            });
        }

        let delete_button = gtk::Button::from_icon_name("user-trash-symbolic");
        delete_button.add_css_class("flat");
        delete_button.set_tooltip_text(Some("Delete Action"));
        {
            let config = config.clone();
            let actions_group = actions_group.clone();
            let rows = rows.clone();
            let parent_window = parent_window.clone();
            let action_id = action.id;
            delete_button.connect_clicked(move |_| {
                config.update(|c| c.custom_actions.retain(|a| a.id != action_id));
                refresh_custom_actions(&actions_group, &rows, &config, &parent_window);
            });
        }

        row.add_suffix(&edit_button);
        row.add_suffix(&delete_button);

        actions_group.add(&row);
        rows.borrow_mut().push(row);
    }
}

/// Rebuilds `theme_row`'s model (the 3 builtins from `THEME_CHOICES`,
/// followed by `config`'s custom themes) and selected index from a fresh
/// `config.snapshot()`. Same "plain fn, not a closure" shape as
/// `refresh_rules`/`refresh_custom_actions` so the New/Edit/Delete button
/// callbacks - which need to call this again after they mutate config -
/// just call it by name.
fn refresh_theme_row(theme_row: &adw::ComboRow, config: &Rc<ConfigStore>) {
    let snapshot = config.snapshot();

    let mut names: Vec<String> = crate::ui::theme::THEME_CHOICES
        .iter()
        .map(|(_, name)| name.to_string())
        .collect();
    names.extend(snapshot.custom_themes.iter().map(|t| t.name.clone()));
    let names_ref: Vec<&str> = names.iter().map(String::as_str).collect();
    theme_row.set_model(Some(&gtk::StringList::new(&names_ref)));

    let builtin_count = crate::ui::theme::THEME_CHOICES.len();
    let selected_index = crate::ui::theme::THEME_CHOICES
        .iter()
        .position(|(id, _)| *id == snapshot.settings.theme.as_deref())
        .or_else(|| {
            let current = snapshot.settings.theme.as_deref()?;
            let custom_id: u64 = current.strip_prefix("custom:")?.parse().ok()?;
            snapshot
                .custom_themes
                .iter()
                .position(|t| t.id == custom_id)
                .map(|i| builtin_count + i)
        })
        .unwrap_or(0) as u32;
    theme_row.set_selected(selected_index);
}

/// Returns the `CustomTheme` currently selected in `theme_row`, or `None`
/// if the selection is one of the 3 builtins ("System Default"/"Minimal"/
/// "SCP Legion") - shared by the Edit/Delete suffix buttons so clicking
/// either while a builtin is selected is silently inert.
fn selected_custom_theme(
    theme_row: &adw::ComboRow,
    config: &Rc<ConfigStore>,
) -> Option<crate::core::theme::CustomTheme> {
    let builtin_count = crate::ui::theme::THEME_CHOICES.len();
    let selected = theme_row.selected() as usize;
    if selected < builtin_count {
        return None;
    }
    config
        .snapshot()
        .custom_themes
        .get(selected - builtin_count)
        .cloned()
}

/// Opens the app's `adw::PreferencesWindow` with a "Categorization" page
/// (rule list + add/edit/delete) and a "General" page (watcher debounce,
/// smart-default-sort toggle). Both pages write straight through to
/// `config.update(...)` on change.
pub fn show_settings(parent: Option<&gtk::Window>, state: AppState, config: Rc<ConfigStore>) {
    let window = adw::PreferencesWindow::builder()
        .default_width(560)
        .default_height(600)
        .modal(true)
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

    // --- Categorization page ---
    let categorization_page = adw::PreferencesPage::builder()
        .title("Categorization")
        .icon_name("folder-symbolic")
        .build();

    let rules_group = adw::PreferencesGroup::builder().title("Rules").build();

    let add_button = gtk::Button::from_icon_name("list-add-symbolic");
    add_button.add_css_class("flat");
    add_button.set_tooltip_text(Some("Add Rule"));
    rules_group.set_header_suffix(Some(&add_button));

    categorization_page.add(&rules_group);
    window.add(&categorization_page);

    let rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));

    {
        let rules_group = rules_group.clone();
        let rows = rows.clone();
        let config = config.clone();
        let state = state.clone();
        let window = window.clone();
        add_button.connect_clicked(move |_| {
            let rules_group = rules_group.clone();
            let rows = rows.clone();
            let config = config.clone();
            let state = state.clone();
            let window = window.clone();
            crate::ui::category_rule_dialog::edit_rule(
                Some(&window.clone().upcast::<gtk::Window>()),
                config.clone(),
                None,
                move || {
                    refresh_rules(&rules_group, &rows, &config, &state, &window);
                },
            );
        });
    }

    refresh_rules(&rules_group, &rows, &config, &state, &window);

    // --- Custom Actions page ---
    // Same "user-defined context-menu entries" idea as Thunar's Custom
    // Actions (see docs/comparison.md) - a shell command with %f/%d
    // placeholders, configured here rather than requiring a Lua plugin.
    let custom_actions_page = adw::PreferencesPage::builder()
        .title("Custom Actions")
        .icon_name("utilities-terminal-symbolic")
        .build();

    let actions_group = adw::PreferencesGroup::builder()
        .title("Actions")
        .description("Shown in the file view's right-click menu")
        .build();

    let add_action_button = gtk::Button::from_icon_name("list-add-symbolic");
    add_action_button.add_css_class("flat");
    add_action_button.set_tooltip_text(Some("Add Custom Action"));
    actions_group.set_header_suffix(Some(&add_action_button));

    custom_actions_page.add(&actions_group);
    window.add(&custom_actions_page);

    let action_rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));

    {
        let actions_group = actions_group.clone();
        let action_rows = action_rows.clone();
        let config = config.clone();
        let window = window.clone();
        add_action_button.connect_clicked(move |_| {
            let actions_group = actions_group.clone();
            let action_rows = action_rows.clone();
            let config = config.clone();
            let window = window.clone();
            crate::ui::custom_action_dialog::edit_action(
                Some(&window.clone().upcast::<gtk::Window>()),
                config.clone(),
                None,
                move || {
                    refresh_custom_actions(&actions_group, &action_rows, &config, &window);
                },
            );
        });
    }

    refresh_custom_actions(&actions_group, &action_rows, &config, &window);

    // --- General page ---
    let general_page = adw::PreferencesPage::builder()
        .title("General")
        .icon_name("preferences-system-symbolic")
        .build();
    let general_group = adw::PreferencesGroup::builder().title("Behavior").build();

    let current = config.snapshot();

    let debounce_row = adw::SpinRow::with_range(100.0, 5000.0, 100.0);
    debounce_row.set_title("Watcher debounce (ms)");
    debounce_row
        .set_subtitle("How long to wait after a filesystem change before refreshing the view");
    debounce_row.set_value(current.settings.watcher_debounce_ms as f64);
    {
        let config = config.clone();
        debounce_row.connect_value_notify(move |row| {
            let value = row.value() as u64;
            config.update(|c| c.settings.watcher_debounce_ms = value);
        });
    }
    general_group.add(&debounce_row);

    let smart_sort_row = adw::SwitchRow::builder()
        .title("Smart default sort")
        .subtitle("Folders first, natural-order names, when no sort is remembered for a folder")
        .active(current.settings.use_smart_default_sort)
        .build();
    {
        let config = config.clone();
        smart_sort_row.connect_active_notify(move |row| {
            let active = row.is_active();
            config.update(|c| c.settings.use_smart_default_sort = active);
        });
    }
    general_group.add(&smart_sort_row);

    let terminal_row = adw::ActionRow::builder()
        .title("Terminal command")
        .subtitle(
            "Program and optional arguments for Open Terminal Here (split on spaces, no shell)",
        )
        .build();
    let terminal_entry = gtk::Entry::builder()
        .text(
            current
                .settings
                .terminal_command
                .clone()
                .unwrap_or_default(),
        )
        .placeholder_text("Auto-detect")
        .valign(gtk::Align::Center)
        .hexpand(true)
        .build();
    {
        let config = config.clone();
        terminal_entry.connect_changed(move |entry| {
            let text = entry.text().trim().to_string();
            config.update(|c| {
                c.settings.terminal_command = if text.is_empty() { None } else { Some(text) }
            });
        });
    }
    terminal_row.add_suffix(&terminal_entry);
    general_group.add(&terminal_row);

    let restore_session_row = adw::SwitchRow::builder()
        .title("Restore last session")
        .subtitle("Reopen the previous session's tabs at startup (ignored when a folder is given on the command line)")
        .active(current.settings.restore_session)
        .build();
    {
        let config = config.clone();
        restore_session_row.connect_active_notify(move |row| {
            let active = row.is_active();
            config.update(|c| c.settings.restore_session = active);
        });
    }
    general_group.add(&restore_session_row);

    general_page.add(&general_group);

    // --- Appearance group: optional CSS theme (ui::theme). "System
    // Default" (index 0, None) applies no custom stylesheet at all - the
    // presets are opt-in, never forced. `~/.config/Loom/custom.css`, if
    // present, always layers on top regardless of this selection (see
    // `ui::theme::apply_theme`'s doc comment) - there's no UI control for
    // that file itself, it's a hand-edited escape hatch, not app-managed
    // config.
    let appearance_group = adw::PreferencesGroup::builder().title("Appearance").build();
    let theme_row = adw::ComboRow::builder()
        .title("Theme")
        .subtitle("Optional custom styling - a hand-edited ~/.config/Loom/custom.css, if present, always applies on top of this")
        .build();
    {
        let config = config.clone();
        theme_row.connect_selected_notify(move |row| {
            let selected = row.selected() as usize;
            let builtin_count = crate::ui::theme::THEME_CHOICES.len();
            let theme_id = if selected < builtin_count {
                crate::ui::theme::THEME_CHOICES[selected]
                    .0
                    .map(|s| s.to_string())
            } else {
                config
                    .snapshot()
                    .custom_themes
                    .get(selected - builtin_count)
                    .map(|t| format!("custom:{}", t.id))
            };
            config.update(|c| c.settings.theme.clone_from(&theme_id));
            crate::ui::theme::apply_theme(theme_id.as_deref(), &config.snapshot().custom_themes);
        });
    }

    let new_theme_button = gtk::Button::from_icon_name("list-add-symbolic");
    new_theme_button.add_css_class("flat");
    new_theme_button.set_valign(gtk::Align::Center);
    new_theme_button.set_tooltip_text(Some("New Theme"));
    {
        let config = config.clone();
        let theme_row = theme_row.clone();
        let window = window.clone();
        new_theme_button.connect_clicked(move |_| {
            let config = config.clone();
            let theme_row = theme_row.clone();
            crate::ui::theme_dialog::edit_theme(
                Some(&window.clone().upcast::<gtk::Window>()),
                config.clone(),
                None,
                move || {
                    refresh_theme_row(&theme_row, &config);
                },
            );
        });
    }
    theme_row.add_suffix(&new_theme_button);

    let edit_theme_button = gtk::Button::from_icon_name("document-edit-symbolic");
    edit_theme_button.add_css_class("flat");
    edit_theme_button.set_valign(gtk::Align::Center);
    edit_theme_button.set_tooltip_text(Some("Edit Theme"));
    {
        let config = config.clone();
        let theme_row = theme_row.clone();
        let window = window.clone();
        edit_theme_button.connect_clicked(move |_| {
            let Some(theme) = selected_custom_theme(&theme_row, &config) else {
                return;
            };
            let config = config.clone();
            let theme_row = theme_row.clone();
            crate::ui::theme_dialog::edit_theme(
                Some(&window.clone().upcast::<gtk::Window>()),
                config.clone(),
                Some(theme),
                move || {
                    refresh_theme_row(&theme_row, &config);
                },
            );
        });
    }
    theme_row.add_suffix(&edit_theme_button);

    let delete_theme_button = gtk::Button::from_icon_name("user-trash-symbolic");
    delete_theme_button.add_css_class("flat");
    delete_theme_button.set_valign(gtk::Align::Center);
    delete_theme_button.set_tooltip_text(Some("Delete Theme"));
    {
        let config = config.clone();
        let theme_row = theme_row.clone();
        let window = window.clone();
        delete_theme_button.connect_clicked(move |_| {
            let Some(theme) = selected_custom_theme(&theme_row, &config) else {
                return;
            };
            let id = theme.id;
            let name = theme.name.clone();
            let config = config.clone();
            let theme_row = theme_row.clone();
            let window = window.clone();
            crate::ui::dialogs::confirm(
                Some(&window.clone().upcast::<gtk::Window>()),
                "Delete Theme?",
                &format!("This permanently deletes \"{name}\". This action cannot be undone."),
                "Delete",
                true,
                move || {
                    config.update(|c| {
                        c.custom_themes.retain(|t| t.id != id);
                        if c.settings.theme.as_deref() == Some(format!("custom:{id}").as_str()) {
                            c.settings.theme = None;
                        }
                    });
                    let snapshot = config.snapshot();
                    crate::ui::theme::apply_theme(
                        snapshot.settings.theme.as_deref(),
                        &snapshot.custom_themes,
                    );
                    refresh_theme_row(&theme_row, &config);
                },
            );
        });
    }
    theme_row.add_suffix(&delete_theme_button);

    refresh_theme_row(&theme_row, &config);
    appearance_group.add(&theme_row);
    general_page.add(&appearance_group);

    // --- Indexing group (still on the General page - index_roots/
    // index_config_extensions/index_max_config_bytes are the three new
    // Settings fields from the Core phase) ---
    let indexing_group = adw::PreferencesGroup::builder().title("Indexing").build();

    // Shared debounce handle: every control below that changes an indexing
    // setting schedules a rebuild through this, so rapid successive changes
    // (typing extensions, dragging the spin button) collapse into a single
    // background index walk instead of racing several overlapping ones.
    let pending_index_rebuild: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

    let roots_summary = current
        .settings
        .index_roots
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let roots_row = adw::ActionRow::builder()
        .title("Index roots")
        .subtitle(if roots_summary.is_empty() {
            "(none)".to_string()
        } else {
            roots_summary
        })
        .build();
    let add_root_button = gtk::Button::with_label("Add current folder");
    add_root_button.add_css_class("flat");
    add_root_button.set_valign(gtk::Align::Center);
    {
        let config = config.clone();
        let state = state.clone();
        let roots_row = roots_row.clone();
        let pending_index_rebuild = pending_index_rebuild.clone();
        add_root_button.connect_clicked(move |_| {
            let dir = state.current_dir();
            config.update(|c| {
                if !c.settings.index_roots.iter().any(|p| p == &dir) {
                    c.settings.index_roots.push(dir.clone());
                }
            });
            let summary = config
                .snapshot()
                .settings
                .index_roots
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let subtitle = if summary.is_empty() {
                "(none)".to_string()
            } else {
                summary
            };
            roots_row.set_subtitle(&subtitle);
            schedule_index_rebuild(&pending_index_rebuild, &state);
        });
    }
    roots_row.add_suffix(&add_root_button);
    indexing_group.add(&roots_row);

    let extensions_row = adw::ActionRow::builder()
        .title("Config file extensions")
        .subtitle("Comma-separated, no dots - files with these extensions are content-indexed")
        .build();
    let extensions_entry = gtk::Entry::builder()
        .text(current.settings.index_config_extensions.join(", "))
        .valign(gtk::Align::Center)
        .hexpand(true)
        .build();
    {
        let config = config.clone();
        let state = state.clone();
        let pending_index_rebuild = pending_index_rebuild.clone();
        extensions_entry.connect_changed(move |entry| {
            let extensions: Vec<String> = entry
                .text()
                .split(',')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            config.update(|c| c.settings.index_config_extensions = extensions.clone());
            schedule_index_rebuild(&pending_index_rebuild, &state);
        });
    }
    extensions_row.add_suffix(&extensions_entry);
    indexing_group.add(&extensions_row);

    let max_bytes_row = adw::SpinRow::with_range(1024.0, 1_048_576.0, 1024.0);
    max_bytes_row.set_title("Max config file size (bytes)");
    max_bytes_row.set_subtitle("Files larger than this are skipped by content indexing");
    max_bytes_row.set_value(current.settings.index_max_config_bytes as f64);
    {
        let config = config.clone();
        let state = state.clone();
        let pending_index_rebuild = pending_index_rebuild.clone();
        max_bytes_row.connect_value_notify(move |row| {
            let value = row.value() as u64;
            config.update(|c| c.settings.index_max_config_bytes = value);
            schedule_index_rebuild(&pending_index_rebuild, &state);
        });
    }
    indexing_group.add(&max_bytes_row);

    general_page.add(&indexing_group);
    window.add(&general_page);

    // --- Plugins page ---
    // `state.plugin_manager()` is `None` only if the plugins directory
    // couldn't be resolved at all (see `AppStateInner::plugin_manager`'s doc
    // comment) - in that vanishingly rare case there's nothing to show, so
    // the whole page is skipped rather than rendering an empty/broken one.
    if let Some(plugin_manager) = state.plugin_manager() {
        let plugins_page = adw::PreferencesPage::builder()
            .title("Plugins")
            .icon_name("application-x-addon-symbolic")
            .build();
        let plugins_group = adw::PreferencesGroup::builder()
            .title("Plugins")
            .description(
                "Loaded from ~/.config/Loom/plugins \u{2014} changes take effect on restart",
            )
            .build();

        let infos = plugin_manager.registry().plugin_infos();
        if infos.is_empty() {
            let dir_subtitle = crate::core::config::plugins_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(could not resolve a plugins directory)".to_string());
            let empty_row = adw::ActionRow::builder()
                .title("No plugins found")
                .subtitle(dir_subtitle)
                .build();
            plugins_group.add(&empty_row);
        } else {
            for info in infos {
                let subtitle = if let Some(err) = &info.load_error {
                    format!("Error: {err}")
                } else if !info.enabled {
                    "Disabled \u{2014} enable and restart to load".to_string()
                } else {
                    format!("v{} \u{2014} {}", info.version, info.description)
                };

                let title = if info.name.is_empty() {
                    info.id.clone()
                } else {
                    info.name.clone()
                };
                let row = adw::SwitchRow::builder()
                    .title(title)
                    .subtitle(subtitle)
                    .active(info.enabled)
                    .build();
                if info.load_error.is_some() {
                    row.add_css_class("error");
                }

                // Same `config.update(...)` + retain/push write-through
                // pattern used elsewhere in this file (e.g.
                // `category_rules.retain(...)` above) - `disabled_plugins`
                // is a plain `Vec<String>` membership list, so "enabled"
                // means "absent from it": toggling on removes this plugin's
                // id, toggling off (re-)adds it, `retain` first guarantees
                // no duplicate entries accumulate across repeated toggles.
                let config = config.clone();
                let id = info.id.clone();
                row.connect_active_notify(move |row| {
                    let active = row.is_active();
                    let id = id.clone();
                    config.update(move |c| {
                        c.settings.disabled_plugins.retain(|p| p != &id);
                        if !active {
                            c.settings.disabled_plugins.push(id.clone());
                        }
                    });
                });

                plugins_group.add(&row);
            }
        }

        plugins_page.add(&plugins_group);
        window.add(&plugins_page);
    }

    window.present();
}
