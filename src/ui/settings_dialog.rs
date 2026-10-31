// `adw::PreferencesWindow` (and its builder/`add` methods, used throughout
// this file) is deprecated since libadwaita 1.6 in favor of
// `adw::PreferencesDialog`, which has a different presentation model
// (dialog overlay vs. top-level window) and builder surface. Migrating is
// a real, behavior-affecting refactor, out of scope for a lint-only
// cleanup — suppressed here rather than worked around.
#![allow(deprecated)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;
use crate::core::config::{ConfigStore, MatchKind, Settings};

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

/// Which `Settings` field a theme combo row edits.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ThemeSlot {
    Single,
    Light,
    Dark,
}

impl ThemeSlot {
    pub(crate) fn get(self, s: &Settings) -> Option<String> {
        match self {
            ThemeSlot::Single => s.theme.clone(),
            ThemeSlot::Light => s.theme_light.clone(),
            ThemeSlot::Dark => s.theme_dark.clone(),
        }
    }

    pub(crate) fn set(self, s: &mut Settings, v: Option<String>) {
        match self {
            ThemeSlot::Single => s.theme = v,
            ThemeSlot::Light => s.theme_light = v,
            ThemeSlot::Dark => s.theme_dark = v,
        }
    }
}

/// Rebuilds `row`'s model (every choice from `ui::theme::theme_choices`,
/// custom themes included) and selection from a fresh `config.snapshot()`.
/// `updating` is raised for the duration so the row's own selected-notify
/// handler ignores the programmatic model/selection changes (otherwise
/// `set_model` would write `theme = None` and apply it before
/// `set_selected` restored the real value).
fn refresh_theme_row(
    row: &adw::ComboRow,
    config: &Rc<ConfigStore>,
    slot: ThemeSlot,
    updating: &Cell<bool>,
) {
    let snapshot = config.snapshot();
    let choices = crate::ui::theme::theme_choices(&snapshot.custom_themes);
    let names: Vec<&str> = choices.iter().map(|(_, n)| n.as_str()).collect();
    let current = slot.get(&snapshot.settings);
    let index = choices
        .iter()
        .position(|(id, _)| *id == current)
        .unwrap_or(0) as u32;
    updating.set(true);
    row.set_model(Some(&gtk::StringList::new(&names)));
    row.set_selected(index);
    updating.set(false);
}

/// The theme id selected in `row` (`None` = System Default).
fn selected_theme_id(row: &adw::ComboRow, config: &Rc<ConfigStore>) -> Option<String> {
    crate::ui::theme::theme_choices(&config.snapshot().custom_themes)
        .into_iter()
        .nth(row.selected() as usize)
        .and_then(|(id, _)| id)
}

/// Whether the "Accent color" row should show: any active slot is the
/// system-accent mode.
fn accent_row_visible(s: &Settings) -> bool {
    let is_accent = |v: &Option<String>| v.as_deref() == Some(crate::ui::theme::SYSTEM_ACCENT_ID);
    if s.theme_follow_system {
        is_accent(&s.theme_light) || is_accent(&s.theme_dark)
    } else {
        is_accent(&s.theme)
    }
}

/// The slot the New/Edit/Delete/Duplicate/Export/Import buttons act on: the
/// single theme, or - in follow-system mode - whichever of light/dark is
/// currently in effect.
pub(crate) fn target_slot(config: &Rc<ConfigStore>) -> ThemeSlot {
    let s = config.snapshot();
    if !s.settings.theme_follow_system {
        ThemeSlot::Single
    } else if adw::StyleManager::default().is_dark() {
        ThemeSlot::Dark
    } else {
        ThemeSlot::Light
    }
}

/// The theme id of the action target (see [`target_slot`]).
fn target_theme_id(config: &Rc<ConfigStore>) -> Option<String> {
    target_slot(config).get(&config.snapshot().settings)
}

/// The saved `CustomTheme` the action target points at, if it is a custom
/// theme (not a built-in).
fn target_custom_theme(config: &Rc<ConfigStore>) -> Option<crate::core::theme::CustomTheme> {
    let id = target_theme_id(config)?;
    if !id.starts_with("custom:") {
        return None;
    }
    crate::ui::theme::palette_of(&id, &config.snapshot().custom_themes)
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
    // present, always layers on top regardless of this selection (and is
    // live-reloaded) - there's no UI control for that file itself, it's a
    // hand-edited escape hatch, not app-managed config.
    let appearance_group = adw::PreferencesGroup::builder().title("Appearance").build();
    // Raised while a combo row is being repopulated programmatically so its
    // selected-notify handler doesn't treat that as a user choice.
    let updating = Rc::new(Cell::new(false));

    let make_combo = |title: &str, subtitle: &str| {
        adw::ComboRow::builder()
            .title(title)
            .subtitle(subtitle)
            .build()
    };
    let theme_row = make_combo(
        "Theme",
        "A hand-edited ~/.config/Loom/custom.css, if present, always applies on top of this",
    );
    let light_row = make_combo("Light theme", "Used while the system is in light mode");
    let dark_row = make_combo("Dark theme", "Used while the system is in dark mode");
    let follow_row = adw::SwitchRow::builder()
        .title("Follow system light/dark")
        .subtitle("Switch between two themes with the desktop's color scheme")
        .active(current.settings.theme_follow_system)
        .build();

    // System-accent color, shown only when that mode is in use.
    let accent_row = adw::ActionRow::builder()
        .title("Accent color")
        .subtitle("Used by the System Accent theme")
        .build();
    let accent_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    accent_button.set_valign(gtk::Align::Center);
    crate::ui::theme_dialog::set_hex(
        &accent_button,
        current
            .settings
            .accent_color
            .as_deref()
            .unwrap_or(crate::ui::theme::DEFAULT_ACCENT),
    );
    {
        let config = config.clone();
        accent_button.connect_rgba_notify(move |button| {
            let hex = crate::ui::theme_dialog::read_hex(button);
            config.update(|c| c.settings.accent_color = Some(hex));
            crate::ui::theme::apply_config(&config.snapshot());
        });
    }
    accent_row.add_suffix(&accent_button);

    for (row, slot) in [
        (&theme_row, ThemeSlot::Single),
        (&light_row, ThemeSlot::Light),
        (&dark_row, ThemeSlot::Dark),
    ] {
        let config = config.clone();
        let updating = updating.clone();
        let accent_row = accent_row.clone();
        row.connect_selected_notify(move |row| {
            if updating.get() {
                return;
            }
            let id = selected_theme_id(row, &config);
            config.update(|c| slot.set(&mut c.settings, id));
            crate::ui::theme::apply_config(&config.snapshot());
            accent_row.set_visible(accent_row_visible(&config.snapshot().settings));
        });
    }

    // Repopulates all three combos and re-derives which rows are visible.
    let refresh_all: Rc<dyn Fn()> = {
        let config = config.clone();
        let updating = updating.clone();
        let (theme_row, light_row, dark_row, accent_row) = (
            theme_row.clone(),
            light_row.clone(),
            dark_row.clone(),
            accent_row.clone(),
        );
        Rc::new(move || {
            refresh_theme_row(&theme_row, &config, ThemeSlot::Single, &updating);
            refresh_theme_row(&light_row, &config, ThemeSlot::Light, &updating);
            refresh_theme_row(&dark_row, &config, ThemeSlot::Dark, &updating);
            let settings = config.snapshot().settings.clone();
            theme_row.set_visible(!settings.theme_follow_system);
            light_row.set_visible(settings.theme_follow_system);
            dark_row.set_visible(settings.theme_follow_system);
            accent_row.set_visible(accent_row_visible(&settings));
        })
    };

    {
        let config = config.clone();
        let refresh_all = refresh_all.clone();
        follow_row.connect_active_notify(move |row| {
            let on = row.is_active();
            config.update(|c| {
                c.settings.theme_follow_system = on;
                if on {
                    // Seed both slots from the current single theme so
                    // turning the switch on doesn't change anything yet.
                    let current = c.settings.theme.clone();
                    if c.settings.theme_light.is_none() {
                        c.settings.theme_light.clone_from(&current);
                    }
                    if c.settings.theme_dark.is_none() {
                        c.settings.theme_dark = current;
                    }
                }
            });
            refresh_all();
            crate::ui::theme::apply_config(&config.snapshot());
        });
    }

    // Management buttons, acting on the target theme (see `target_slot`).
    let manage_row = adw::ActionRow::builder()
        .title("Manage themes")
        .subtitle("Create, edit, duplicate, import or export")
        .build();
    let icon_button = |icon: &str, tooltip: &str| {
        let button = gtk::Button::from_icon_name(icon);
        button.add_css_class("flat");
        button.set_valign(gtk::Align::Center);
        button.set_tooltip_text(Some(tooltip));
        button
    };
    let parent_window = window.clone().upcast::<gtk::Window>();

    let new_theme_button = icon_button("list-add-symbolic", "New Theme");
    {
        let config = config.clone();
        let refresh_all = refresh_all.clone();
        let parent_window = parent_window.clone();
        new_theme_button.connect_clicked(move |_| {
            let refresh_all = refresh_all.clone();
            crate::ui::theme_dialog::edit_theme(
                Some(&parent_window),
                config.clone(),
                None,
                move || refresh_all(),
            );
        });
    }

    let edit_theme_button = icon_button("document-edit-symbolic", "Edit Theme");
    {
        let config = config.clone();
        let refresh_all = refresh_all.clone();
        let parent_window = parent_window.clone();
        edit_theme_button.connect_clicked(move |_| {
            let Some(theme) = target_custom_theme(&config) else {
                return;
            };
            let refresh_all = refresh_all.clone();
            crate::ui::theme_dialog::edit_theme(
                Some(&parent_window),
                config.clone(),
                Some(theme),
                move || refresh_all(),
            );
        });
    }

    let duplicate_theme_button = icon_button("edit-copy-symbolic", "Duplicate Theme");
    {
        let config = config.clone();
        let refresh_all = refresh_all.clone();
        let parent_window = parent_window.clone();
        let window = window.clone();
        duplicate_theme_button.connect_clicked(move |_| {
            let Some(mut theme) = target_theme_id(&config)
                .and_then(|id| crate::ui::theme::palette_of(&id, &config.snapshot().custom_themes))
            else {
                window.add_toast(adw::Toast::new("Select a theme with its own palette first"));
                return;
            };
            theme.name = format!("{} (copy)", theme.name);
            let refresh_all = refresh_all.clone();
            crate::ui::theme_dialog::edit_theme_from(
                Some(&parent_window),
                config.clone(),
                None,
                Some(theme),
                move || refresh_all(),
            );
        });
    }

    let delete_theme_button = icon_button("user-trash-symbolic", "Delete Theme");
    {
        let config = config.clone();
        let refresh_all = refresh_all.clone();
        let parent_window = parent_window.clone();
        delete_theme_button.connect_clicked(move |_| {
            let Some(theme) = target_custom_theme(&config) else {
                return;
            };
            let refresh_all = refresh_all.clone();
            crate::ui::theme_dialog::confirm_delete_theme(
                Some(&parent_window),
                config.clone(),
                theme.id,
                &theme.name,
                move || refresh_all(),
            );
        });
    }

    let export_theme_button = icon_button("document-save-symbolic", "Export Theme...");
    {
        let config = config.clone();
        let parent_window = parent_window.clone();
        let window = window.clone();
        export_theme_button.connect_clicked(move |_| {
            let Some(theme) = target_theme_id(&config)
                .and_then(|id| crate::ui::theme::palette_of(&id, &config.snapshot().custom_themes))
            else {
                window.add_toast(adw::Toast::new("Select a theme with its own palette first"));
                return;
            };
            let dialog = gtk::FileDialog::new();
            dialog.set_title("Export Theme");
            let slug: String = theme
                .name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            dialog.set_initial_name(Some(&format!("{slug}.json")));
            let window = window.clone();
            dialog.save(
                Some(&parent_window),
                gtk::gio::Cancellable::NONE,
                move |result| {
                    let Ok(file) = result else {
                        return; // cancelled
                    };
                    let message = match file.path() {
                        Some(path) => {
                            match std::fs::write(&path, crate::core::theme::theme_to_json(&theme)) {
                                Ok(()) => "Theme exported".to_string(),
                                Err(e) => format!("Export failed: {e}"),
                            }
                        }
                        None => "Export failed: not a local file".to_string(),
                    };
                    window.add_toast(adw::Toast::new(&message));
                },
            );
        });
    }

    let import_theme_button = icon_button("document-open-symbolic", "Import Theme...");
    {
        let config = config.clone();
        let refresh_all = refresh_all.clone();
        let parent_window = parent_window.clone();
        let window = window.clone();
        import_theme_button.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::new();
            dialog.set_title("Import Theme");
            let config = config.clone();
            let refresh_all = refresh_all.clone();
            let window = window.clone();
            dialog.open(
                Some(&parent_window),
                gtk::gio::Cancellable::NONE,
                move |result| {
                    let Ok(file) = result else {
                        return; // cancelled
                    };
                    let parsed = file
                        .path()
                        .ok_or_else(|| "not a local file".to_string())
                        .and_then(|path| {
                            let len = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
                            if len > 256 * 1024 {
                                return Err("file is too large to be a theme".to_string());
                            }
                            std::fs::read_to_string(&path).map_err(|e| e.to_string())
                        })
                        .and_then(|text| crate::core::theme::theme_from_json(&text));
                    match parsed {
                        Ok(mut theme) => {
                            let slot = target_slot(&config);
                            config.update(|c| {
                                theme.id = c.next_custom_theme_id;
                                c.next_custom_theme_id += 1;
                                slot.set(&mut c.settings, Some(format!("custom:{}", theme.id)));
                                c.custom_themes.push(theme);
                            });
                            crate::ui::theme::apply_config(&config.snapshot());
                            refresh_all();
                            window.add_toast(adw::Toast::new("Theme imported"));
                        }
                        Err(e) => {
                            window.add_toast(adw::Toast::new(&format!("Import failed: {e}")));
                        }
                    }
                },
            );
        });
    }

    for button in [
        &new_theme_button,
        &edit_theme_button,
        &duplicate_theme_button,
        &delete_theme_button,
        &export_theme_button,
        &import_theme_button,
    ] {
        manage_row.add_suffix(button);
    }

    refresh_all();
    appearance_group.add(&follow_row);
    appearance_group.add(&theme_row);
    appearance_group.add(&light_row);
    appearance_group.add(&dark_row);
    appearance_group.add(&accent_row);
    appearance_group.add(&manage_row);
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
