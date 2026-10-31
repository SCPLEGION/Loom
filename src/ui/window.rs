use gio::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::AdwDialogExt;

/// How many closed tabs `Ctrl+Shift+T` can bring back.
const MAX_CLOSED_TABS: usize = 10;

/// True if the window's currently focused widget is (or is nested inside)
/// a `GtkEditable` implementor (`gtk::Entry`/`gtk::SearchEntry`/
/// `gtk::PasswordEntry`/`gtk::SpinButton`, all backed by an internal
/// `gtk::Text`). GTK4 dispatches application-level accelerators in the
/// *capture* phase, before the focused widget's own key controllers ever
/// run - so a `win.*` accelerator bound to a key that also has native
/// meaning inside a text entry (Ctrl+C/X/V, Ctrl+A, Ctrl+Z/Shift+Z,
/// Delete/Shift+Delete) would otherwise steal that key from whatever the
/// user is typing. Every accelerator handler that targets the file view's
/// selection or the current directory must check this first.
fn text_input_has_focus(window: &adw::ApplicationWindow) -> bool {
    let mut widget = gtk::prelude::RootExt::focus(window);
    while let Some(w) = widget {
        if w.is::<gtk::Editable>() {
            return true;
        }
        widget = w.parent();
    }
    false
}

/// Forwards one of `GtkText`'s own installed widget actions
/// (`clipboard.copy`/`clipboard.cut`/`clipboard.paste`/
/// `selection.select-all`/`text.undo`/`text.redo`) to whatever editable
/// currently has focus, so guarding a `win.*` handler with
/// `text_input_has_focus` doesn't silently swallow the key - the key still
/// needs to reach the entry and do what it natively does there.
fn forward_to_focused_editable(window: &adw::ApplicationWindow, action_name: &str) {
    if let Some(widget) = gtk::prelude::RootExt::focus(window) {
        let _ = widget.activate_action(action_name, None);
    }
}

/// Deletes one character around the cursor of whatever editable currently
/// has focus - forwarding for Delete/Shift+Delete, which (unlike
/// copy/cut/paste/undo/redo/select-all above) `GtkText` does not expose as
/// a named widget action; `GtkEditable`'s own selection/position/delete
/// methods are the only way to reproduce native forward-delete behavior.
fn forward_delete_to_focused_editable(window: &adw::ApplicationWindow, forward: bool) {
    let Some(widget) = gtk::prelude::RootExt::focus(window) else {
        return;
    };
    let Ok(editable) = widget.downcast::<gtk::Editable>() else {
        return;
    };
    if editable.selection_bounds().is_some() {
        editable.delete_selection();
        return;
    }
    let pos = editable.position();
    if forward {
        editable.delete_text(pos, pos + 1);
    } else if pos > 0 {
        editable.delete_text(pos - 1, pos);
    }
}

/// Builds the window shell: an `adw::TabView`/`adw::TabBar` holding one or
/// more tabs, each an independent `build_tab` instance (own toolbar,
/// sidebar, file view, `AppState` - see that function's doc comment for
/// what's shared vs. per-tab). `win.xyz` actions resolve per-tab (each
/// tab's content root gets its own `"win"` `SimpleActionGroup`, which
/// shadows anything registered directly on `window`/`app` under that same
/// prefix for that tab's subtree) - `new-tab`/`close-tab` are therefore
/// registered on `app` under `"app."` instead, since those two need to
/// resolve identically no matter which tab has focus.
///
/// The *selected* tab's group is additionally installed on the window
/// itself, kept in sync by `install_selected_tab_actions` below - see that
/// function's doc comment for why the per-tab-widget group alone isn't
/// enough for `app.set_accels_for_action("win.…")` to work.
pub fn build_window(
    app: &adw::Application,
    start_dir: std::path::PathBuf,
    restore_allowed: bool,
    config: std::rc::Rc<crate::core::config::ConfigStore>,
    stores: crate::core::app_state::Stores,
) -> adw::ApplicationWindow {
    // Last session's tabs, only when no directory was requested on the
    // command line and the user hasn't turned the feature off. Directories
    // that vanished since are dropped; if none survive we fall back to the
    // normal start dir. Each entry keeps its original index so the saved
    // active tab can be mapped onto the survivors.
    let initial_settings = config.snapshot().settings.clone();
    let restored: Vec<(usize, std::path::PathBuf)> =
        if restore_allowed && initial_settings.restore_session {
            initial_settings
                .session_tabs
                .iter()
                .enumerate()
                .filter(|(_, p)| p.is_dir())
                .map(|(i, p)| (i, p.clone()))
                .collect()
        } else {
            Vec::new()
        };
    let start_dir = restored
        .first()
        .map(|(_, p)| p.clone())
        .unwrap_or(start_dir);

    let tab_view = adw::TabView::new();
    let tab_bar = adw::TabBar::builder().view(&tab_view).build();

    let window_toolbar_view = adw::ToolbarView::new();
    window_toolbar_view.add_top_bar(&tab_bar);
    window_toolbar_view.set_content(Some(&tab_view));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .default_width(if initial_settings.window_width > 0 {
            initial_settings.window_width
        } else {
            1000
        })
        .default_height(if initial_settings.window_height > 0 {
            initial_settings.window_height
        } else {
            700
        })
        .content(&window_toolbar_view)
        .build();
    if initial_settings.window_maximized {
        window.maximize();
    }

    // Narrow windows: sidebars become overlays instead of eating the width.
    if let Ok(condition) = adw::BreakpointCondition::parse("max-width: 600sp") {
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.connect_apply(|_| set_all_sidebars_collapsed(true));
        breakpoint.connect_unapply(|_| set_all_sidebars_collapsed(false));
        adw::prelude::AdwApplicationWindowExt::add_breakpoint(&window, breakpoint);
    }

    // Confirms every close-page request immediately - a file manager has no
    // "unsaved changes" concept to prompt about. Without a handler here,
    // AdwTabView leaves the page waiting on a confirmation that never
    // arrives and the tab never actually closes.
    //
    // Also remembers the closed tab's directory (bounded, newest last) for
    // `app.reopen-closed-tab`.
    let closed_tabs: std::rc::Rc<std::cell::RefCell<Vec<std::path::PathBuf>>> =
        std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let closed_tabs_for_close = closed_tabs.clone();
    tab_view.connect_close_page(move |view, page| {
        // SAFETY: same qdata contract as the other `app-state` readers.
        let dir = unsafe {
            page.data::<crate::core::app_state::AppState>("app-state")
                .map(|ptr| ptr.as_ref().current_dir())
        };
        if let Some(dir) = dir {
            let mut stack = closed_tabs_for_close.borrow_mut();
            stack.push(dir);
            if stack.len() > MAX_CLOSED_TABS {
                stack.remove(0);
            }
        }
        // SAFETY: same qdata contract as above. Tear the tab's state down
        // first so its watcher, action group and callbacks stop keeping it
        // alive once the page is gone.
        unsafe {
            if let Some(ptr) = page.data::<crate::core::app_state::AppState>("app-state") {
                ptr.as_ref().teardown();
            }
        }
        view.close_page_finish(page, true);
        glib::Propagation::Stop
    });

    let (first_tab_content, first_tab_state) = build_tab(
        app,
        &window,
        config.clone(),
        stores.clone(),
        start_dir.clone(),
        true,
    );
    // Exactly once per process, not once per `AppState`: the quick-open
    // index is a single shared store now, so having each tab build it meant
    // every Ctrl+T kicked off a redundant full walk of the index roots and a
    // redundant full rebuild of the same table.
    first_tab_state.build_index_now();

    let first_page = tab_view.append(&first_tab_content);
    attach_tab_labels(&first_page, &first_tab_state, &start_dir);
    // SAFETY: `AppState` is `Rc`-based, single-threaded like the rest of
    // this app - qdata is GTK's own supported way to attach arbitrary Rust
    // data to a GObject's lifetime, freed automatically when the `TabPage`
    // is destroyed. This is what lets `new-tab` below read back "whichever
    // tab is currently selected"'s directory without a separate
    // `TabPage` <-> `AppState` map to keep in sync by hand.
    //
    // Set *before* `set_selected_page` so the `selected-page` handler wired
    // up below (and `install_selected_tab_actions`) always finds a fully
    // populated page.
    unsafe {
        first_page.set_data("app-state", first_tab_state);
    }
    tab_view.set_selected_page(&first_page);

    let window_for_tab_switch = window.clone();
    tab_view.connect_selected_page_notify(move |view| {
        install_selected_tab_actions(&window_for_tab_switch, view);
    });
    install_selected_tab_actions(&window, &tab_view);

    // `new-tab` opens at the currently *selected* tab's directory (reading
    // its `AppState` back via the qdata attached above), falling back to
    // home only if no page is selected - shouldn't happen since there's
    // always at least one tab, but a file manager with no menu to show is
    // worse than one that guesses wrong. Plugins remain first-tab-only
    // (`is_first_tab` below): they bind to one `AppState` at load time, so
    // the Lua API's `navigate`/`current_dir`/etc. calls always act on that
    // one tab's state regardless of which tab is focused when a hook fires.
    let open_tab: std::rc::Rc<dyn Fn(std::path::PathBuf)> = {
        let app = app.clone();
        let window = window.clone();
        let tab_view = tab_view.clone();
        let config = config.clone();
        let stores = stores.clone();
        std::rc::Rc::new(move |start_dir: std::path::PathBuf| {
            let (content, state) = build_tab(
                &app,
                &window,
                config.clone(),
                stores.clone(),
                start_dir.clone(),
                false,
            );
            let page = tab_view.append(&content);
            attach_tab_labels(&page, &state, &start_dir);
            unsafe {
                page.set_data("app-state", state);
            }
            tab_view.set_selected_page(&page);
        })
    };

    let new_tab_action = gio::SimpleAction::new("new-tab", None);
    let tab_view_for_new_tab = tab_view.clone();
    let open_tab_for_new = open_tab.clone();
    new_tab_action.connect_activate(move |_, _| {
        let start_dir = tab_view_for_new_tab
            .selected_page()
            .and_then(|page| unsafe {
                page.data::<crate::core::app_state::AppState>("app-state")
                    .map(|ptr| ptr.as_ref().current_dir())
            })
            .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()))
            .unwrap_or_else(|| std::path::PathBuf::from("/"));
        open_tab_for_new(start_dir);
    });
    app.add_action(&new_tab_action);

    // Opens a tab at an explicit directory (the path travels as a
    // bytestring variant so non-UTF-8 names survive). Backs "Open in New
    // Tab" and middle-click on a folder.
    let open_tab_at_action =
        gio::SimpleAction::new("open-tab-at", Some(glib::VariantTy::BYTE_STRING));
    let open_tab_for_at = open_tab.clone();
    open_tab_at_action.connect_activate(move |_, parameter| {
        if let Some(dir) = parameter.and_then(|v| v.get::<std::path::PathBuf>()) {
            open_tab_for_at(dir);
        }
    });
    app.add_action(&open_tab_at_action);

    let reopen_tab_action = gio::SimpleAction::new("reopen-closed-tab", None);
    let open_tab_for_reopen = open_tab.clone();
    reopen_tab_action.connect_activate(move |_, _| {
        // Pop in its own statement so the `RefMut` is released before
        // `open_tab` runs (it doesn't touch the stack, but stay safe).
        let dir = closed_tabs.borrow_mut().pop();
        if let Some(dir) = dir {
            open_tab_for_reopen(dir);
        }
    });
    app.add_action(&reopen_tab_action);

    let next_tab_action = gio::SimpleAction::new("next-tab", None);
    let tab_view_for_next = tab_view.clone();
    next_tab_action.connect_activate(move |_, _| cycle_tab(&tab_view_for_next, 1));
    app.add_action(&next_tab_action);

    let prev_tab_action = gio::SimpleAction::new("prev-tab", None);
    let tab_view_for_prev = tab_view.clone();
    prev_tab_action.connect_activate(move |_, _| cycle_tab(&tab_view_for_prev, -1));
    app.add_action(&prev_tab_action);

    // Alt+1..Alt+8 jump to that tab; 9 always means "last tab", browser
    // style, whatever the tab count.
    let goto_tab_action = gio::SimpleAction::new("goto-tab", Some(glib::VariantTy::INT32));
    let tab_view_for_goto = tab_view.clone();
    goto_tab_action.connect_activate(move |_, parameter| {
        let Some(n) = parameter.and_then(|v| v.get::<i32>()) else {
            return;
        };
        let count = tab_view_for_goto.n_pages();
        let index = if n >= 9 { count - 1 } else { n - 1 };
        if (0..count).contains(&index) {
            tab_view_for_goto.set_selected_page(&tab_view_for_goto.nth_page(index));
        }
    });
    app.add_action(&goto_tab_action);

    let close_tab_action = gio::SimpleAction::new("close-tab", None);
    let tab_view_for_close = tab_view.clone();
    close_tab_action.connect_activate(move |_, _| {
        // Refuses to close the last tab rather than leaving the window
        // content-less (there's no "close window" fallback wired here).
        if tab_view_for_close.n_pages() > 1
            && let Some(page) = tab_view_for_close.selected_page()
        {
            tab_view_for_close.close_page(&page);
        }
    });
    app.add_action(&close_tab_action);

    // Restored tabs beyond the first, then the remembered active one.
    for (_, dir) in restored.iter().skip(1) {
        open_tab(dir.clone());
    }
    if restored.len() > 1 {
        let active = restored
            .iter()
            .position(|(i, _)| *i == initial_settings.session_active_tab)
            .unwrap_or(0) as i32;
        tab_view.set_selected_page(&tab_view.nth_page(active));
    }

    let shortcuts_action = gio::SimpleAction::new("show-shortcuts", None);
    let window_for_shortcuts = window.clone();
    shortcuts_action.connect_activate(move |_, _| {
        crate::ui::shortcuts::build_dialog().present(Some(&window_for_shortcuts));
    });
    app.add_action(&shortcuts_action);

    let about_action = gio::SimpleAction::new("about", None);
    let window_for_about = window.clone();
    about_action.connect_activate(move |_, _| {
        let about = adw::AboutDialog::new();
        about.set_application_name("Loom");
        about.set_application_icon("io.github.scplegion.Loom");
        about.set_version(env!("CARGO_PKG_VERSION"));
        about.set_developer_name("SCPLEGION");
        about.set_developers(&["SCPLEGION"]);
        about.set_license_type(gtk::License::Gpl30);
        about.set_website(env!("CARGO_PKG_REPOSITORY"));
        about.present(Some(&window_for_about));
    });
    app.add_action(&about_action);

    // Every accelerator comes from one table, which also feeds the F1 dialog.
    crate::ui::shortcuts::register(app);

    // Persist window geometry and the open tabs. Size is only recorded
    // while not maximized, so un-maximizing later restores a sane size.
    let config_for_close = config.clone();
    let tab_view_for_close_request = tab_view.clone();
    window.connect_close_request(move |window| {
        let maximized = window.is_maximized();
        let (width, height) = (window.width(), window.height());
        let tabs: Vec<std::path::PathBuf> = (0..tab_view_for_close_request.n_pages())
            .filter_map(|i| {
                let page = tab_view_for_close_request.nth_page(i);
                // SAFETY: same qdata contract as the other `app-state` readers.
                unsafe {
                    page.data::<crate::core::app_state::AppState>("app-state")
                        .map(|ptr| ptr.as_ref().current_dir())
                }
            })
            .collect();
        let active = tab_view_for_close_request
            .selected_page()
            .map(|p| tab_view_for_close_request.page_position(&p) as usize)
            .unwrap_or(0);
        config_for_close.update(|cfg| {
            cfg.settings.window_maximized = maximized;
            if !maximized && width > 0 && height > 0 {
                cfg.settings.window_width = width;
                cfg.settings.window_height = height;
            }
            cfg.settings.session_tabs = tabs;
            cfg.settings.session_active_tab = active;
        });
        glib::Propagation::Proceed
    });
    window.present();
    window
}

/// Installs the currently selected tab's `"win"` action group on the window
/// itself, replacing whichever tab's group was there before.
///
/// This is what makes every `app.set_accels_for_action("win.…")` binding in
/// `build_tab` actually fire. GTK installs application accelerators as a
/// `GTK_SHORTCUT_SCOPE_GLOBAL` shortcut controller on the window, so the
/// named action is activated *from the window root*, and action lookup
/// walks the widget tree **upwards** only. A `"win"` group inserted on the
/// tab's content root (which `build_tab` still does, for the popovers and
/// header menus) is therefore invisible to accelerator dispatch: the menu
/// entries worked, every keyboard shortcut silently did nothing.
///
/// Installing only the *selected* tab's group - rather than merging them -
/// keeps the existing per-tab semantics: a shortcut acts on the tab you're
/// looking at, exactly like the context menu already did.
fn install_selected_tab_actions(window: &adw::ApplicationWindow, tab_view: &adw::TabView) {
    // SAFETY: same contract as the `set_data("app-state", …)` call sites -
    // `AppState` is `Rc`-based and single-threaded, and the qdata was
    // written on this same thread before the page was ever selected.
    let group = tab_view.selected_page().and_then(|page| unsafe {
        page.data::<crate::core::app_state::AppState>("app-state")
            .and_then(|ptr| ptr.as_ref().action_group())
    });
    window.insert_action_group("win", group.as_ref());
}

/// Selects the tab `delta` positions away from the current one, wrapping.
fn cycle_tab(tab_view: &adw::TabView, delta: i32) {
    let count = tab_view.n_pages();
    if count < 2 {
        return;
    }
    let current = tab_view
        .selected_page()
        .map(|p| tab_view.page_position(&p))
        .unwrap_or(0);
    let next = (current + delta).rem_euclid(count);
    tab_view.set_selected_page(&tab_view.nth_page(next));
}

/// Sets a tab's title and full-path tooltip now and keeps both in step with
/// the tab's navigation. The callback holds the page weakly: the `AppState`
/// lives in the page's qdata, so a strong reference would be a cycle.
fn attach_tab_labels(
    page: &adw::TabPage,
    state: &crate::core::app_state::AppState,
    dir: &std::path::Path,
) {
    page.set_title(&tab_title(dir));
    page.set_tooltip(&dir.display().to_string());
    let weak = page.downgrade();
    state.set_on_dir_changed(move |dir| {
        if let Some(page) = weak.upgrade() {
            page.set_title(&tab_title(dir));
            page.set_tooltip(&dir.display().to_string());
        }
    });
}

thread_local! {
    // Every tab's sidebar split view (with the user's own show_sidebar choice,
    // remembered while the window is narrow and the sidebar is collapsed), so
    // the window-level breakpoint can collapse them all (tabs are separate
    // widget trees).
    static SPLIT_VIEWS: std::cell::RefCell<Vec<(glib::WeakRef<adw::OverlaySplitView>, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static SIDEBAR_COLLAPSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tracks a tab's split view and puts it in the window's current
/// (collapsed / docked) state.
fn register_split_view(split_view: &adw::OverlaySplitView) {
    let collapsed = SIDEBAR_COLLAPSED.with(|c| c.get());
    // A tab opened while narrow has no earlier choice: restore as shown.
    let user_choice = if collapsed {
        true
    } else {
        split_view.shows_sidebar()
    };
    apply_collapsed(split_view, collapsed, user_choice);
    SPLIT_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        views.retain(|(w, _)| w.upgrade().is_some());
        views.push((split_view.downgrade(), user_choice));
    });
}

fn apply_collapsed(split_view: &adw::OverlaySplitView, collapsed: bool, restore_show: bool) {
    split_view.set_collapsed(collapsed);
    split_view.set_show_sidebar(if collapsed { false } else { restore_show });
}

fn set_all_sidebars_collapsed(collapsed: bool) {
    SIDEBAR_COLLAPSED.with(|c| c.set(collapsed));
    SPLIT_VIEWS.with(|views| {
        for (weak, saved) in views.borrow_mut().iter_mut() {
            let Some(view) = weak.upgrade() else {
                continue;
            };
            if collapsed && !view.is_collapsed() {
                // Remember what the user had before the narrow layout hid it.
                *saved = view.shows_sidebar();
            }
            apply_collapsed(&view, collapsed, *saved);
        }
    });
}

fn tab_title(dir: &std::path::Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.display().to_string())
}

/// Builds one tab's entire content: header bar, navigation toolbar,
/// sidebar, file view, preview pane, and every `win.*` action/accel/menu
/// entry this app defines - each tab is a fully independent
/// `core::app_state::AppState` with its own history/selection/watcher, not
/// a view onto shared state. `win.*` actions live in a `SimpleActionGroup`
/// inserted on the returned root widget (not `window.add_action`, which
/// would put them on the window's single shared native action map) so
/// each tab's shortcuts/menus resolve against *that tab's* actions only -
/// see `build_window`'s doc comment for why `new-tab`/`close-tab` are the
/// one exception, registered on `app` instead.
///
/// `is_first_tab` gates the plugin system (discovery, loading, the
/// "Plugins" context-menu section, custom columns, the `Startup` event):
/// plugins bind to one `AppState` at load time, so only the first tab
/// loads them - see the "known v1 limitation" note in `build_window`.
fn build_tab(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    config: std::rc::Rc<crate::core::config::ConfigStore>,
    stores: crate::core::app_state::Stores,
    start_dir: std::path::PathBuf,
    is_first_tab: bool,
) -> (gtk::Widget, crate::core::app_state::AppState) {
    let action_group = gio::SimpleActionGroup::new();

    let window_title = adw::WindowTitle::new("Loom", "");
    let header_bar = adw::HeaderBar::builder()
        .title_widget(&window_title)
        .build();

    let main_menu = gio::Menu::new();
    main_menu.append(Some("New Tab"), Some("app.new-tab"));
    main_menu.append(Some("Close Tab"), Some("app.close-tab"));
    let organize_section = gio::Menu::new();
    organize_section.append(Some("Organize Now"), Some("win.organize-now"));
    organize_section.append(Some("Disk Usage\u{2026}"), Some("win.disk-usage"));
    main_menu.append_section(None, &organize_section);
    let quick_open_section = gio::Menu::new();
    quick_open_section.append(Some("Quick Open"), Some("win.quick-open"));
    main_menu.append_section(None, &quick_open_section);
    let network_section = gio::Menu::new();
    network_section.append(
        Some("Connect to Server\u{2026}"),
        Some("win.connect-to-server"),
    );
    main_menu.append_section(None, &network_section);
    let settings_section = gio::Menu::new();
    settings_section.append(Some("Settings"), Some("win.open-settings"));
    settings_section.append(Some("Keyboard Shortcuts"), Some("app.show-shortcuts"));
    settings_section.append(Some("About Loom"), Some("app.about"));
    main_menu.append_section(None, &settings_section);
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&main_menu)
        .tooltip_text("Main Menu")
        .build();
    menu_button.update_property(&[gtk::accessible::Property::Label("Main Menu")]);
    header_bar.pack_end(&menu_button);

    // Sidebar toggle; bound to the split view's `show-sidebar` further down
    // (the split view doesn't exist yet at this point).
    let sidebar_toggle = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-symbolic")
        .tooltip_text("Toggle Sidebar (F9)")
        .active(true)
        .build();
    sidebar_toggle.update_property(&[gtk::accessible::Property::Label("Toggle Sidebar")]);
    header_bar.pack_start(&sidebar_toggle);

    let (
        scrolled_file_view,
        store,
        selection_model,
        column_view,
        name_column,
        size_column,
        modified_column,
        file_view_state_cell,
        grid_view,
        view_stack,
        optional_columns,
        sort_model,
    ) = crate::ui::file_view::build_file_view(config.clone());
    // The "Type" header is the only UI offering a by-type sort, so
    // `AppState` needs a handle on it (it restores remembered sorts).
    let type_column = optional_columns
        .iter()
        .find(|(id, _)| *id == "type")
        .map(|(_, column)| column.clone())
        .expect("build_file_view always creates the type column");
    let crate::ui::toolbar::NavigationBar {
        nav_box,
        back_button,
        forward_button,
        up_button,
        address_entry,
        path_bar,
    } = crate::ui::toolbar::build_navigation_bar();

    // "View" menu (grouping + row density): built here, alongside the
    // hamburger Settings menu, for consistency - appended directly into the
    // toolbar's nav_box rather than growing `build_navigation_bar`'s return
    // tuple, since nav_box is already a plain gtk::Box the caller can append
    // to.
    let view_menu = gio::Menu::new();
    let view_mode_section = gio::Menu::new();
    view_mode_section.append(Some("List View"), Some("win.view-mode::list"));
    view_mode_section.append(Some("Grid View"), Some("win.view-mode::grid"));
    view_menu.append_section(None, &view_mode_section);
    let group_by_section = gio::Menu::new();
    group_by_section.append(Some("No Grouping"), Some("win.group-by::none"));
    group_by_section.append(Some("Group by Date"), Some("win.group-by::date"));
    view_menu.append_section(None, &group_by_section);
    let density_section = gio::Menu::new();
    density_section.append(Some("Compact View"), Some("win.compact-view"));
    density_section.append(Some("Show Preview"), Some("win.show-preview"));
    view_menu.append_section(None, &density_section);
    let visibility_section = gio::Menu::new();
    visibility_section.append(Some("Show Hidden Files"), Some("win.show-hidden"));
    visibility_section.append(Some("Folders First"), Some("win.folders-first"));
    visibility_section.append(Some("Filter in Folder"), Some("win.filter"));
    view_menu.append_section(None, &visibility_section);
    let zoom_section = gio::Menu::new();
    zoom_section.append(Some("Zoom In"), Some("win.zoom-in"));
    zoom_section.append(Some("Zoom Out"), Some("win.zoom-out"));
    zoom_section.append(Some("Reset Zoom"), Some("win.zoom-reset"));
    view_menu.append_section(None, &zoom_section);
    // Optional columns (Type/Permissions/Owner/Group), hidden by default -
    // toggled from a submenu rather than the flat density_section above so
    // the main View menu doesn't grow four extra rows most users never
    // touch. Backing "win.col-*" actions are wired up further down, right
    // after `optional_columns` (from `build_file_view`) is in scope.
    let columns_menu = gio::Menu::new();
    columns_menu.append(Some("Type"), Some("win.col-type"));
    columns_menu.append(Some("Permissions"), Some("win.col-permissions"));
    columns_menu.append(Some("Owner"), Some("win.col-owner"));
    columns_menu.append(Some("Group"), Some("win.col-group"));
    view_menu.append_submenu(Some("Columns"), &columns_menu);
    let view_menu_button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .menu_model(&view_menu)
        .tooltip_text("View Options")
        .build();
    view_menu_button.update_property(&[gtk::accessible::Property::Label("View Options")]);
    nav_box.append(&view_menu_button);

    let status_label = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(4)
        .build();

    let state = crate::core::app_state::AppState::new(
        store,
        selection_model.clone(),
        start_dir,
        back_button.clone(),
        forward_button.clone(),
        up_button.clone(),
        address_entry.clone(),
        status_label.clone(),
        config,
        column_view.clone(),
        name_column,
        size_column,
        modified_column,
        type_column,
        sort_model,
        stores,
    );
    *file_view_state_cell.borrow_mut() = Some(state.clone());

    // Breadcrumbs follow the tab's directory. `AppState` only syncs the
    // address entry's text on a real navigation, so a text change is the
    // (single-slot-callback-free) signal that the directory moved; the bar
    // itself re-reads `current_dir()` and ignores edits in progress.
    let state_crumb_nav = state.downgrade();
    path_bar.connect_navigate(move |path| {
        if let Some(state) = state_crumb_nav.upgrade() {
            state.navigate_to(path);
        }
    });
    let state_crumb_dir = state.downgrade();
    path_bar.connect_current_dir(move || {
        state_crumb_dir
            .upgrade()
            .map(|s| s.current_dir())
            .unwrap_or_default()
    });
    path_bar.refresh();

    // Header title: folder name + item count.
    let update_title = {
        let state = state.downgrade();
        let window_title = window_title.clone();
        let selection_model = selection_model.clone();
        move || {
            let Some(state) = state.upgrade() else {
                return;
            };
            let home = directories::BaseDirs::new()
                .map(|b| b.home_dir().to_path_buf())
                .unwrap_or_default();
            window_title.set_title(&crate::ui::path_bar::folder_title(
                &state.current_dir(),
                &home,
            ));
            window_title.set_subtitle(&crate::ui::path_bar::items_subtitle(
                selection_model.n_items(),
            ));
        }
    };
    update_title();
    let path_bar_changed = path_bar.clone();
    let update_title_changed = update_title.clone();
    address_entry.connect_changed(move |_| {
        if !path_bar_changed.is_editing() {
            path_bar_changed.refresh();
        }
        update_title_changed();
    });
    selection_model.connect_items_changed(move |_, _, _, _| update_title());

    let state_back = state.clone();
    back_button.connect_clicked(move |_| {
        state_back.go_back();
    });

    let state_forward = state.clone();
    forward_button.connect_clicked(move |_| {
        state_forward.go_forward();
    });

    let state_up = state.clone();
    up_button.connect_clicked(move |_| {
        state_up.go_up();
    });

    let state_address = state.clone();
    let view_stack_activate = view_stack.clone();
    address_entry.connect_activate(move |entry| {
        let target = crate::core::path_complete::parse_address_input(
            &entry.text(),
            &state_address.current_dir(),
        );
        if target.is_file() {
            // A file path: show its folder with the file selected.
            state_address.navigate_and_select(target);
        } else if target.is_dir() {
            state_address.navigate_to(target);
        } else {
            state_address.show_toast(&format!("Path not found: {}", target.display()));
            entry.set_text(&state_address.current_dir().display().to_string());
        }
        // The entry is about to be swapped out for the breadcrumbs; park
        // keyboard focus on the file view rather than letting it vanish.
        if let Some(child) = view_stack_activate.visible_child() {
            child.grab_focus();
        }
    });

    // Tab completes the typed path to the longest common prefix of the
    // matching subdirectories. Capture phase so the entry's own focus-move
    // on Tab never gets a say.
    let state_complete = state.clone();
    let address_complete_controller = gtk::EventControllerKey::new();
    address_complete_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    address_complete_controller.connect_key_pressed(move |controller, keyval, _, modifiers| {
        let plain = !modifiers.intersects(
            gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SHIFT_MASK,
        );
        if keyval != gtk::gdk::Key::Tab || !plain {
            return glib::Propagation::Proceed;
        }
        if let Some(entry) = controller.widget().and_downcast::<gtk::Entry>() {
            let typed = entry.text().to_string();
            let dir =
                crate::core::path_complete::completion_dir(&typed, &state_complete.current_dir());
            let names = crate::core::path_complete::list_subdir_names(&dir);
            if let Some(completed) = crate::core::path_complete::complete(&typed, &names) {
                entry.set_text(&completed);
                entry.set_position(-1);
            }
        }
        glib::Propagation::Stop
    });
    address_entry.add_controller(address_complete_controller);

    // Escape restores the address bar to the current directory and hands
    // keyboard focus back to whichever file view is visible, discarding
    // whatever was typed - same "cancel this edit" idiom as `quick_open`'s
    // window-level Escape handler, just scoped to this one entry instead of
    // a whole window.
    let state_escape = state.clone();
    let address_entry_escape = address_entry.clone();
    let view_stack_escape = view_stack.clone();
    let address_escape_controller = gtk::EventControllerKey::new();
    address_escape_controller.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gtk::gdk::Key::Escape {
            let dir_text = state_escape.current_dir().display().to_string();
            address_entry_escape.set_text(&dir_text);
            if let Some(child) = view_stack_escape.visible_child() {
                child.grab_focus();
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    address_entry.add_controller(address_escape_controller);

    let (preview_widget, preview_controller) = crate::ui::preview_pane::build_preview_pane();
    let preview_controller = std::rc::Rc::new(preview_controller);
    // Hidden by default - `win.show-preview` (View menu) reveals it. Stays
    // in the layout either way (see `content_paned` below); GtkPaned hides
    // the separator/space for a non-visible child automatically.
    preview_widget.set_visible(false);

    let state_selection = state.clone();
    let preview_controller_selection = preview_controller.clone();
    let preview_widget_selection = preview_widget.clone();
    let action_group_selection = action_group.clone();
    // Shared by the selection-changed handler and the "current folder
    // selected" callback, so both keep the same actions enabled.
    let sync_selection_state = {
        let state_selection = state_selection.clone();
        move || {
            let paths = state_selection.selected_paths();
            let single = if paths.len() == 1 {
                paths.into_iter().next()
            } else {
                None
            };
            // "Open in New Tab" only applies to exactly one selected folder.
            if let Some(action) = action_group_selection
                .lookup_action("open-in-new-tab")
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(single.as_ref().is_some_and(|p| p.is_dir()));
            }
            // Same-type selection needs a real item, never the bare folder.
            if let Some(action) = action_group_selection
                .lookup_action("select-same-type")
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(state_selection.selected_items().len() == 1);
            }
            // Hidden pane: skip the work; toggling it on refreshes it.
            if preview_widget_selection.is_visible() {
                preview_controller_selection.show(single);
            }
        }
    };
    let sync_for_selection = sync_selection_state.clone();
    let state_for_selection_changed = state.clone();
    selection_model.connect_selection_changed(move |sel, _, _| {
        // A real selection supersedes "the folder is selected".
        if !sel.selection().is_empty() {
            state_for_selection_changed.set_dir_selected(false);
        }
        state_for_selection_changed.update_status();
        sync_for_selection();
    });
    let path_bar_selected = path_bar.clone();
    state.set_on_dir_selected_changed(move |on| {
        path_bar_selected.set_current_selected(on);
        sync_selection_state();
    });

    let state_activate = state.clone();
    let selection_model_activate = selection_model.clone();
    column_view.connect_activate(move |_, position| {
        if let Some(obj) = selection_model_activate.item(position)
            && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
        {
            let entry = boxed.borrow::<crate::core::fs_model::FileEntry>();
            if entry.is_dir {
                state_activate.navigate_to(entry.path.clone());
            } else {
                let _ = gio::AppInfo::launch_default_for_uri(
                    &gio::File::for_path(&entry.path).uri(),
                    None::<&gio::AppLaunchContext>,
                );
            }
        }
    });

    // Same activate handling as `column_view` above - grid view is an
    // alternative presentation of the same rows, not a different feature
    // set, so double-click/Enter must behave identically in both.
    let state_grid_activate = state.clone();
    let selection_model_grid_activate = selection_model.clone();
    grid_view.connect_activate(move |_, position| {
        if let Some(obj) = selection_model_grid_activate.item(position)
            && let Ok(boxed) = obj.downcast::<glib::BoxedAnyObject>()
        {
            let entry = boxed.borrow::<crate::core::fs_model::FileEntry>();
            if entry.is_dir {
                state_grid_activate.navigate_to(entry.path.clone());
            } else {
                let _ = gio::AppInfo::launch_default_for_uri(
                    &gio::File::for_path(&entry.path).uri(),
                    None::<&gio::AppLaunchContext>,
                );
            }
        }
    });

    let sidebar = crate::ui::sidebar::build_sidebar(state.clone());

    // Ctrl+F filter bar above the file view. `connect_entry` lets the bar
    // own Escape/search-mode bookkeeping for the entry; clearing the filter
    // when it closes is handled below.
    let filter_entry = gtk::SearchEntry::builder()
        .placeholder_text("Filter this folder")
        .hexpand(true)
        .build();
    let filter_bar = gtk::SearchBar::builder()
        .show_close_button(true)
        .child(&filter_entry)
        .build();
    filter_bar.connect_entry(&filter_entry);

    // Empty-state placeholder floated over the file view. Not targetable so
    // drops/clicks on the (empty) background still reach the view beneath.
    let empty_page = adw::StatusPage::builder()
        .icon_name("folder-symbolic")
        .title("Folder is empty")
        .visible(false)
        .can_target(false)
        .build();
    let file_overlay = gtk::Overlay::new();
    file_overlay.set_child(Some(&scrolled_file_view));
    file_overlay.add_overlay(&empty_page);
    let file_area = gtk::Box::new(gtk::Orientation::Vertical, 0);
    file_area.append(&filter_bar);
    file_area.append(&file_overlay);
    file_overlay.set_vexpand(true);

    state.set_empty_page(empty_page);
    state.set_filter_widgets(filter_bar.clone(), filter_entry.clone());
    let state_filter_changed = state.clone();
    filter_entry.connect_search_changed(move |entry| {
        state_filter_changed.set_filter(&entry.text());
    });
    let filter_bar_stop = filter_bar.clone();
    filter_entry.connect_stop_search(move |_| filter_bar_stop.set_search_mode(false));
    let state_filter_closed = state.clone();
    let filter_entry_closed = filter_entry.clone();
    let view_stack_closed = view_stack.clone();
    filter_bar.connect_search_mode_enabled_notify(move |bar| {
        if bar.is_search_mode() {
            return;
        }
        // Closing the bar drops the filter. Only hand focus back to the file
        // view if the entry actually had it - a navigation also closes the
        // bar and must not steal focus from, say, the address bar.
        let had_focus = bar.root().and_then(|root| root.focus()).is_some_and(|w| {
            w == *filter_entry_closed.upcast_ref::<gtk::Widget>()
                || w.is_ancestor(&filter_entry_closed)
        });
        filter_entry_closed.set_text("");
        state_filter_closed.set_filter("");
        if had_focus && let Some(child) = view_stack_closed.visible_child() {
            child.grab_focus();
        }
    });

    let content_paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&file_area)
        .end_child(&preview_widget)
        .position(700)
        .resize_start_child(true)
        .shrink_start_child(false)
        .build();

    // Collapsible sidebar: a docked column on wide windows, an overlay once
    // the window breakpoint collapses it (see `build_window`).
    let split_view = adw::OverlaySplitView::builder()
        .sidebar(&sidebar)
        .content(&content_paned)
        .min_sidebar_width(180.0)
        .max_sidebar_width(280.0)
        .sidebar_width_fraction(0.2)
        .show_sidebar(true)
        .build();
    sidebar_toggle
        .bind_property("active", &split_view, "show-sidebar")
        .bidirectional()
        .sync_create()
        .build();
    register_split_view(&split_view);

    // Wraps the content (not the top/bottom bars) so undo/redo/paste/delete
    // toasts float over the file view, matching Nautilus' toast placement.
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&split_view));

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.add_top_bar(&nav_box);
    toolbar_view.set_content(Some(&toast_overlay));
    toolbar_view.add_bottom_bar(&status_label);
    toolbar_view.add_bottom_bar(&crate::ui::transfer_progress::attach_to(&state));

    let new_folder_action = gio::SimpleAction::new("new-folder", None);
    let state_new_folder = state.clone();
    let window_new_folder = window.clone();
    new_folder_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_new_folder) {
            return;
        }
        state_new_folder.create_new_folder();
    });
    action_group.add_action(&new_folder_action);

    let new_file_action = gio::SimpleAction::new("new-file", None);
    let state_new_file = state.clone();
    let window_new_file = window.clone();
    new_file_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_new_file) {
            return;
        }
        state_new_file.create_new_file();
    });
    action_group.add_action(&new_file_action);

    let duplicate_action = gio::SimpleAction::new("duplicate", None);
    let state_duplicate = state.clone();
    let window_duplicate = window.clone();
    duplicate_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_duplicate) {
            return;
        }
        state_duplicate.duplicate_selected();
    });
    action_group.add_action(&duplicate_action);

    let copy_path_action = gio::SimpleAction::new("copy-path", None);
    let state_copy_path = state.clone();
    let window_copy_path = window.clone();
    copy_path_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_copy_path) {
            return;
        }
        state_copy_path.copy_selection_text(false);
    });
    action_group.add_action(&copy_path_action);

    let copy_name_action = gio::SimpleAction::new("copy-name", None);
    let state_copy_name = state.clone();
    let window_copy_name = window.clone();
    copy_name_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_copy_name) {
            return;
        }
        state_copy_name.copy_selection_text(true);
    });
    action_group.add_action(&copy_name_action);

    let open_terminal_action = gio::SimpleAction::new("open-terminal", None);
    let state_open_terminal = state.clone();
    let window_open_terminal = window.clone();
    open_terminal_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_open_terminal) {
            return;
        }
        state_open_terminal.open_terminal_here();
    });
    action_group.add_action(&open_terminal_action);

    let create_link_action = gio::SimpleAction::new("create-link", None);
    let state_create_link = state.clone();
    let window_create_link = window.clone();
    create_link_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_create_link) {
            return;
        }
        state_create_link.create_links_selected();
    });
    action_group.add_action(&create_link_action);

    let copy_to_action = gio::SimpleAction::new("copy-to", None);
    let state_copy_to = state.clone();
    let window_copy_to = window.clone();
    copy_to_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_copy_to) {
            return;
        }
        state_copy_to.transfer_selected_to(false);
    });
    action_group.add_action(&copy_to_action);

    let move_to_action = gio::SimpleAction::new("move-to", None);
    let state_move_to = state.clone();
    let window_move_to = window.clone();
    move_to_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_move_to) {
            return;
        }
        state_move_to.transfer_selected_to(true);
    });
    action_group.add_action(&move_to_action);

    let rename_action = gio::SimpleAction::new("rename", None);
    let state_rename = state.clone();
    let window_rename = window.clone();
    rename_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_rename) {
            return;
        }
        state_rename.rename_selected();
    });
    action_group.add_action(&rename_action);

    let bulk_rename_action = gio::SimpleAction::new("bulk-rename", None);
    let state_bulk_rename = state.clone();
    let window_bulk_rename = window.clone();
    bulk_rename_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_bulk_rename) {
            return;
        }
        crate::ui::bulk_rename_dialog::show_bulk_rename(
            Some(&window_bulk_rename.clone().upcast::<gtk::Window>()),
            state_bulk_rename.clone(),
        );
    });
    action_group.add_action(&bulk_rename_action);

    let delete_action = gio::SimpleAction::new("delete", None);
    let state_delete = state.clone();
    let window_delete = window.clone();
    delete_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_delete) {
            forward_delete_to_focused_editable(&window_delete, true);
            return;
        }
        state_delete.delete_selected(false);
    });
    action_group.add_action(&delete_action);

    let delete_permanent_action = gio::SimpleAction::new("delete-permanent", None);
    let state_delete_permanent = state.clone();
    let window_delete_permanent = window.clone();
    delete_permanent_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_delete_permanent) {
            forward_delete_to_focused_editable(&window_delete_permanent, true);
            return;
        }
        state_delete_permanent.delete_selected(true);
    });
    action_group.add_action(&delete_permanent_action);

    let copy_action = gio::SimpleAction::new("copy", None);
    let state_copy = state.clone();
    let window_copy = window.clone();
    copy_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_copy) {
            forward_to_focused_editable(&window_copy, "clipboard.copy");
            return;
        }
        state_copy.set_clipboard(crate::core::app_state::ClipboardMode::Copy);
    });
    action_group.add_action(&copy_action);

    let cut_action = gio::SimpleAction::new("cut", None);
    let state_cut = state.clone();
    let window_cut = window.clone();
    cut_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_cut) {
            forward_to_focused_editable(&window_cut, "clipboard.cut");
            return;
        }
        state_cut.set_clipboard(crate::core::app_state::ClipboardMode::Cut);
    });
    action_group.add_action(&cut_action);

    let paste_action = gio::SimpleAction::new("paste", None);
    let state_paste = state.clone();
    let window_paste = window.clone();
    paste_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_paste) {
            forward_to_focused_editable(&window_paste, "clipboard.paste");
            return;
        }
        state_paste.paste();
    });
    action_group.add_action(&paste_action);

    let undo_action = gio::SimpleAction::new("undo", None);
    undo_action.set_enabled(false);
    let state_undo = state.clone();
    let window_undo = window.clone();
    undo_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_undo) {
            forward_to_focused_editable(&window_undo, "text.undo");
            return;
        }
        state_undo.undo();
    });
    action_group.add_action(&undo_action);

    let redo_action = gio::SimpleAction::new("redo", None);
    redo_action.set_enabled(false);
    let state_redo = state.clone();
    let window_redo = window.clone();
    redo_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_redo) {
            forward_to_focused_editable(&window_redo, "text.redo");
            return;
        }
        state_redo.redo();
    });
    action_group.add_action(&redo_action);

    let select_all_action = gio::SimpleAction::new("select-all", None);
    let selection_model_select_all = selection_model.clone();
    let window_select_all = window.clone();
    select_all_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_select_all) {
            forward_to_focused_editable(&window_select_all, "selection.select-all");
            return;
        }
        selection_model_select_all.select_all();
    });
    action_group.add_action(&select_all_action);

    let select_pattern_action = gio::SimpleAction::new("select-pattern", None);
    let state_select_pattern = state.clone();
    let window_select_pattern = window.clone();
    select_pattern_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_select_pattern) {
            return;
        }
        let state = state_select_pattern.clone();
        crate::ui::dialogs::prompt_pattern(
            Some(&window_select_pattern.clone().upcast::<gtk::Window>()),
            move |patterns, add| state.select_by_pattern(&patterns, add),
        );
    });
    action_group.add_action(&select_pattern_action);

    let invert_selection_action = gio::SimpleAction::new("invert-selection", None);
    let state_invert = state.clone();
    let window_invert = window.clone();
    invert_selection_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_invert) {
            return;
        }
        state_invert.invert_selection();
    });
    action_group.add_action(&invert_selection_action);

    let select_same_type_action = gio::SimpleAction::new("select-same-type", None);
    select_same_type_action.set_enabled(false);
    let state_same_type = state.clone();
    let window_same_type = window.clone();
    select_same_type_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_same_type) {
            return;
        }
        state_same_type.select_same_type();
    });
    action_group.add_action(&select_same_type_action);

    let clear_selection_action = gio::SimpleAction::new("clear-selection", None);
    let state_clear = state.clone();
    let selection_model_clear = selection_model.clone();
    let window_clear_selection = window.clone();
    let filter_bar_escape = filter_bar.clone();
    clear_selection_action.connect_activate(move |_, _| {
        // Escape is an app accelerator, so it reaches here before the filter
        // entry's own handler would see it: close (and thereby clear) the
        // filter bar first.
        if filter_bar_escape.is_search_mode() && text_input_has_focus(&window_clear_selection) {
            filter_bar_escape.set_search_mode(false);
            return;
        }
        if text_input_has_focus(&window_clear_selection) {
            return;
        }
        selection_model_clear.unselect_all();
        if state_clear.is_dir_selected() {
            state_clear.set_dir_selected(false);
        }
    });
    action_group.add_action(&clear_selection_action);

    let open_action = gio::SimpleAction::new("open", None);
    let state_open = state.clone();
    open_action.connect_activate(move |_, _| {
        let paths = state_open.selected_paths();
        if paths.len() == 1 {
            let path = &paths[0];
            if path.is_dir() {
                state_open.navigate_to(path.clone());
            } else {
                let _ = gio::AppInfo::launch_default_for_uri(
                    &gio::File::for_path(path).uri(),
                    None::<&gio::AppLaunchContext>,
                );
            }
        }
    });
    action_group.add_action(&open_action);

    let open_with_action = gio::SimpleAction::new("open-with", None);
    let state_open_with = state.clone();
    let window_open_with = window.clone();
    open_with_action.connect_activate(move |_, _| {
        let paths = state_open_with.selected_paths();
        if let Some(path) = paths.into_iter().next() {
            crate::ui::open_with_dialog::show_open_with(
                Some(&window_open_with.clone().upcast::<gtk::Window>()),
                path,
            );
        }
    });
    action_group.add_action(&open_with_action);

    let refresh_action = gio::SimpleAction::new("refresh", None);
    let state_refresh = state.clone();
    refresh_action.connect_activate(move |_, _| {
        state_refresh.refresh();
    });
    action_group.add_action(&refresh_action);

    let properties_action = gio::SimpleAction::new("properties", None);
    let state_properties = state.clone();
    let window_properties = window.clone();
    properties_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_properties) {
            return;
        }
        let paths = state_properties.selected_paths();
        if paths.len() > 1 {
            crate::ui::properties_dialog::show_properties_multi(
                Some(&window_properties.clone().upcast::<gtk::Window>()),
                &paths,
            );
            return;
        }
        let entry = if paths.len() == 1 {
            entry_from_path(&paths[0])
        } else {
            entry_from_path(&state_properties.current_dir())
        };
        if let Some(entry) = entry {
            crate::ui::properties_dialog::show_properties(
                Some(&window_properties.clone().upcast::<gtk::Window>()),
                &entry,
            );
        }
    });
    action_group.add_action(&properties_action);

    let add_bookmark_action = gio::SimpleAction::new("add-bookmark", None);
    let state_add_bookmark = state.clone();
    let window_add_bookmark = window.clone();
    add_bookmark_action.connect_activate(move |_, _| {
        if text_input_has_focus(&window_add_bookmark) {
            return;
        }
        let dir = state_add_bookmark.current_dir();
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        state_add_bookmark.add_bookmark(name, dir);
    });
    action_group.add_action(&add_bookmark_action);

    let toggle_starred_action = gio::SimpleAction::new("toggle-starred", None);
    let state_toggle_starred = state.clone();
    toggle_starred_action.connect_activate(move |_, _| {
        let paths = state_toggle_starred.selected_paths();
        if paths.is_empty() {
            return;
        }
        state_toggle_starred.toggle_starred(paths);
    });
    action_group.add_action(&toggle_starred_action);

    // Stateful "group-by" action backing the View menu's radio-style entries:
    // the activated target's string parameter ("none"/"date") both selects
    // the grouping and becomes the new state, so the menu's checkmark tracks
    // it automatically. `AppState::apply_group_for_current_dir` also calls
    // `set_state` on this same action whenever the user navigates to a
    // different folder, so the menu reflects *that* folder's remembered
    // grouping rather than staying stuck on the previous one.
    let group_by_action = gio::SimpleAction::new_stateful(
        "group-by",
        Some(glib::VariantTy::STRING),
        &"none".to_variant(),
    );
    let state_group_by = state.clone();
    group_by_action.connect_activate(move |action, parameter| {
        let Some(value) = parameter.and_then(|v| v.str()) else {
            return;
        };
        let group_by = match value {
            "date" => crate::core::folder_db::GroupBy::Date,
            _ => crate::core::folder_db::GroupBy::None,
        };
        state_group_by.set_group_by(group_by);
        action.set_state(&value.to_variant());
    });
    action_group.add_action(&group_by_action);

    // Stateful "view-mode" action, same radio-target idiom as group-by:
    // switches which child of `view_stack` (built in `build_file_view`) is
    // visible. List and grid share one `selection_model`/`store`, so
    // switching preserves the current selection and scroll position is the
    // only thing that resets.
    let view_mode_action = gio::SimpleAction::new_stateful(
        "view-mode",
        Some(glib::VariantTy::STRING),
        &"list".to_variant(),
    );
    let view_stack_for_mode = view_stack.clone();
    let column_view_for_mode = column_view.clone();
    let grid_view_for_mode = grid_view.clone();
    view_mode_action.connect_activate(move |action, parameter| {
        let Some(value) = parameter.and_then(|v| v.str()) else {
            return;
        };
        view_stack_for_mode.set_visible_child_name(value);
        // Keyboard focus follows the visible view - otherwise switching
        // modes leaves focus on the now-hidden one and arrow keys stop
        // doing anything until the user clicks a cell.
        if value == "grid" {
            grid_view_for_mode.grab_focus();
        } else {
            column_view_for_mode.grab_focus();
        }
        action.set_state(&value.to_variant());
    });
    action_group.add_action(&view_mode_action);

    // Stateful boolean "compact-view" action: a boolean-stateful action
    // renders as a checkable menu item automatically in a PopoverMenu, no
    // special menu-building needed beyond the plain `append` above.
    let compact_view_action = gio::SimpleAction::new_stateful(
        "compact-view",
        None,
        &state.config().snapshot().settings.compact_view.to_variant(),
    );
    let state_compact_view = state.clone();
    compact_view_action.connect_activate(move |action, _parameter| {
        let current = action
            .state()
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let new_value = !current;
        state_compact_view.set_compact_view(new_value);
        action.set_state(&new_value.to_variant());
    });
    action_group.add_action(&compact_view_action);

    // Stateful boolean "show-preview" action, same idiom as compact-view.
    // Toggling just flips the preview widget's visibility - GtkPaned
    // collapses the separator/space for a hidden child on its own, no
    // extra layout bookkeeping needed.
    let show_preview_action =
        gio::SimpleAction::new_stateful("show-preview", None, &false.to_variant());
    let preview_widget_toggle = preview_widget.clone();
    let preview_controller_toggle = preview_controller.clone();
    let state_show_preview = state.clone();
    show_preview_action.connect_activate(move |action, _parameter| {
        let current = action
            .state()
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        let new_value = !current;
        preview_widget_toggle.set_visible(new_value);
        if new_value {
            let paths = state_show_preview.selected_paths();
            let single = if paths.len() == 1 {
                paths.into_iter().next()
            } else {
                None
            };
            preview_controller_toggle.show(single);
        }
        action.set_state(&new_value.to_variant());
    });
    action_group.add_action(&show_preview_action);

    // Stateful boolean "col-*" actions (Type/Permissions/Owner/Group), same
    // idiom as compact-view/show-preview above. Persists to
    // `Settings.visible_columns` (global, not per-folder, matching
    // compact-view) so the chosen columns survive a restart.
    for (id, column) in optional_columns {
        let action = gio::SimpleAction::new_stateful(
            &format!("col-{id}"),
            None,
            &column.is_visible().to_variant(),
        );
        let column_toggle = column.clone();
        let state_columns = state.clone();
        let id_owned = id.to_string();
        action.connect_activate(move |action, _parameter| {
            let current = action
                .state()
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            let new_value = !current;
            column_toggle.set_visible(new_value);
            let id_for_update = id_owned.clone();
            state_columns.config().update(move |cfg| {
                if new_value {
                    if !cfg
                        .settings
                        .visible_columns
                        .iter()
                        .any(|v| v == &id_for_update)
                    {
                        cfg.settings.visible_columns.push(id_for_update);
                    }
                } else {
                    cfg.settings.visible_columns.retain(|v| v != &id_for_update);
                }
            });
            action.set_state(&new_value.to_variant());
        });
        action_group.add_action(&action);
    }

    // Stateful boolean "show-hidden" / "folders-first" actions, same idiom as
    // compact-view, but initialised from the persisted setting. The
    // AppState setters apply them to every open tab and resync each tab's
    // action state.
    let initial_settings = state.config().snapshot().settings.clone();
    let show_hidden_action = gio::SimpleAction::new_stateful(
        "show-hidden",
        None,
        &initial_settings.show_hidden.to_variant(),
    );
    let state_show_hidden = state.clone();
    show_hidden_action.connect_activate(move |action, _parameter| {
        let current = action
            .state()
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        state_show_hidden.set_show_hidden(!current);
    });
    action_group.add_action(&show_hidden_action);

    let folders_first_action = gio::SimpleAction::new_stateful(
        "folders-first",
        None,
        &initial_settings.folders_first.to_variant(),
    );
    let state_folders_first = state.clone();
    folders_first_action.connect_activate(move |action, _parameter| {
        let current = action.state().and_then(|v| v.get::<bool>()).unwrap_or(true);
        state_folders_first.set_folders_first(!current);
    });
    action_group.add_action(&folders_first_action);

    // Ctrl+F: reveal the in-folder filter bar and focus its entry.
    let filter_action = gio::SimpleAction::new("filter", None);
    let filter_bar_open = filter_bar.clone();
    let filter_entry_open = filter_entry.clone();
    filter_action.connect_activate(move |_, _| {
        filter_bar_open.set_search_mode(true);
        filter_entry_open.grab_focus();
        filter_entry_open.select_region(0, -1);
    });
    action_group.add_action(&filter_action);

    // Zoom (icon/thumbnail size), shared across tabs via the config.
    for (name, delta) in [("zoom-in", 1), ("zoom-out", -1)] {
        let zoom_action = gio::SimpleAction::new(name, None);
        let state_zoom = state.clone();
        zoom_action.connect_activate(move |_, _| state_zoom.zoom_by(delta));
        action_group.add_action(&zoom_action);
    }
    let zoom_reset_action = gio::SimpleAction::new("zoom-reset", None);
    let state_zoom_reset = state.clone();
    zoom_reset_action.connect_activate(move |_, _| state_zoom_reset.set_zoom_level(0));
    action_group.add_action(&zoom_reset_action);

    // Ctrl+scroll over the file view zooms. Capture phase so the
    // ScrolledWindow doesn't consume the wheel first; smooth-scroll deltas
    // are accumulated so one trackpad swipe is a step or two, not a dive to
    // the zoom limit.
    let state_wheel = state.clone();
    let wheel_accum = std::rc::Rc::new(std::cell::Cell::new(0.0f64));
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    wheel.connect_scroll(move |controller, _dx, dy| {
        if !controller
            .current_event_state()
            .contains(gtk::gdk::ModifierType::CONTROL_MASK)
        {
            return glib::Propagation::Proceed;
        }
        let total = wheel_accum.get() + dy;
        if total.abs() >= 1.0 {
            // Wheel up (negative dy) zooms in.
            state_wheel.zoom_by(if total < 0.0 { 1 } else { -1 });
            wheel_accum.set(0.0);
        } else {
            wheel_accum.set(total);
        }
        glib::Propagation::Stop
    });
    view_stack.add_controller(wheel);

    let open_settings_action = gio::SimpleAction::new("open-settings", None);
    let state_settings = state.clone();
    let window_settings = window.clone();
    open_settings_action.connect_activate(move |_, _| {
        crate::ui::settings_dialog::show_settings(
            Some(&window_settings.clone().upcast::<gtk::Window>()),
            state_settings.clone(),
            state_settings.config(),
        );
    });
    action_group.add_action(&open_settings_action);

    let connect_to_server_action = gio::SimpleAction::new("connect-to-server", None);
    let state_connect = state.clone();
    let window_connect = window.clone();
    connect_to_server_action.connect_activate(move |_, _| {
        crate::ui::connect_server_dialog::show_connect_to_server(
            Some(&window_connect.clone().upcast::<gtk::Window>()),
            state_connect.clone(),
        );
    });
    action_group.add_action(&connect_to_server_action);

    let organize_action = gio::SimpleAction::new("organize-now", None);
    let state_organize = state.clone();
    organize_action.connect_activate(move |_, _| {
        state_organize.organize_now();
    });
    action_group.add_action(&organize_action);

    let extract_archive_action = gio::SimpleAction::new("extract-archive", None);
    let state_extract = state.clone();
    extract_archive_action.connect_activate(move |_, _| {
        state_extract.extract_selected_archive();
    });
    action_group.add_action(&extract_archive_action);

    // Parameterized like `group-by`/`view-mode` above, not two separate
    // no-arg actions - one dispatch site, and the menu items below just
    // supply a different target string each.
    let compress_action = gio::SimpleAction::new("compress", Some(glib::VariantTy::STRING));
    let state_compress = state.clone();
    compress_action.connect_activate(move |_, parameter| {
        let format = match parameter.and_then(|v| v.str()) {
            Some("targz") => crate::core::app_state::CompressFormat::TarGz,
            Some("7z") => crate::core::app_state::CompressFormat::SevenZ,
            _ => crate::core::app_state::CompressFormat::Zip,
        };
        state_compress.compress_selected(format, None);
    });
    action_group.add_action(&compress_action);

    let compress_with_password_action = gio::SimpleAction::new("compress-with-password", None);
    let state_compress_password = state.clone();
    let window_compress_password = window.clone();
    compress_with_password_action.connect_activate(move |_, _| {
        let state = state_compress_password.clone();
        crate::ui::compress_password_dialog::show_compress_password_prompt(
            Some(&window_compress_password.clone().upcast::<gtk::Window>()),
            move |format, password| {
                state.compress_selected(format, Some(password));
            },
        );
    });
    action_group.add_action(&compress_with_password_action);

    let disk_usage_action = gio::SimpleAction::new("disk-usage", None);
    let state_disk_usage = state.clone();
    let window_disk_usage = window.clone();
    disk_usage_action.connect_activate(move |_, _| {
        crate::ui::disk_usage_dialog::show_disk_usage(
            Some(&window_disk_usage.clone().upcast::<gtk::Window>()),
            state_disk_usage.clone(),
        );
    });
    action_group.add_action(&disk_usage_action);

    let quick_open_action = gio::SimpleAction::new("quick-open", None);
    let state_quick_open = state.clone();
    let window_quick_open = window.clone();
    quick_open_action.connect_activate(move |_, _| {
        crate::ui::quick_open::show_quick_open(
            Some(&window_quick_open.clone().upcast::<gtk::Window>()),
            state_quick_open.clone(),
        );
    });
    action_group.add_action(&quick_open_action);

    // History/navigation actions. These are plain forwards to `AppState`;
    // no `text_input_has_focus` guard since none of these keys mean anything
    // inside a text entry.
    let go_back_action = gio::SimpleAction::new("go-back", None);
    let state_go_back = state.clone();
    go_back_action.connect_activate(move |_, _| state_go_back.go_back());
    action_group.add_action(&go_back_action);

    let go_forward_action = gio::SimpleAction::new("go-forward", None);
    let state_go_forward = state.clone();
    go_forward_action.connect_activate(move |_, _| state_go_forward.go_forward());
    action_group.add_action(&go_forward_action);

    let go_up_action = gio::SimpleAction::new("go-up", None);
    let state_go_up = state.clone();
    go_up_action.connect_activate(move |_, _| state_go_up.go_up());
    action_group.add_action(&go_up_action);

    let toggle_sidebar_action = gio::SimpleAction::new("toggle-sidebar", None);
    let sidebar_toggle_action = sidebar_toggle.clone();
    toggle_sidebar_action.connect_activate(move |_, _| {
        sidebar_toggle_action.set_active(!sidebar_toggle_action.is_active());
    });
    action_group.add_action(&toggle_sidebar_action);

    let go_home_action = gio::SimpleAction::new("go-home", None);
    let state_go_home = state.clone();
    go_home_action.connect_activate(move |_, _| {
        if let Some(dirs) = directories::BaseDirs::new() {
            state_go_home.navigate_to(dirs.home_dir().to_path_buf());
        }
    });
    action_group.add_action(&go_home_action);

    let focus_location_action = gio::SimpleAction::new("focus-location", None);
    let path_bar_focus = path_bar.clone();
    focus_location_action.connect_activate(move |_, _| path_bar_focus.start_edit());
    action_group.add_action(&focus_location_action);

    // Only meaningful for a single selected folder; its enabled state is
    // kept in sync from the selection-changed handler above.
    let open_in_new_tab_action = gio::SimpleAction::new("open-in-new-tab", None);
    open_in_new_tab_action.set_enabled(false);
    let state_open_in_tab = state.clone();
    let app_open_in_tab = app.clone();
    open_in_new_tab_action.connect_activate(move |_, _| {
        let paths = state_open_in_tab.selected_paths();
        if let [path] = paths.as_slice()
            && path.is_dir()
        {
            gio::prelude::ActionGroupExt::activate_action(
                &app_open_in_tab,
                "open-tab-at",
                Some(&path.to_variant()),
            );
        }
    });
    action_group.add_action(&open_in_new_tab_action);

    // Backspace = up, but only from the file views: it's attached to them
    // (bubble phase) rather than registered as an accelerator, so address
    // bar / dialog entries keep their normal Backspace.
    for view in [
        column_view.clone().upcast::<gtk::Widget>(),
        grid_view.clone().upcast::<gtk::Widget>(),
    ] {
        let state_backspace = state.clone();
        let backspace = gtk::EventControllerKey::new();
        backspace.connect_key_pressed(move |_, keyval, _, modifiers| {
            let plain = !modifiers.intersects(
                gtk::gdk::ModifierType::CONTROL_MASK
                    | gtk::gdk::ModifierType::ALT_MASK
                    | gtk::gdk::ModifierType::SHIFT_MASK,
            );
            if keyval == gtk::gdk::Key::BackSpace && plain {
                state_backspace.go_up();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        view.add_controller(backspace);
    }

    // Mouse side buttons (8 = back, 9 = forward) anywhere over the tab.
    // Capture phase so a row/entry that claims clicks can't swallow them.
    let state_mouse_nav = state.clone();
    let mouse_nav = gtk::GestureClick::new();
    mouse_nav.set_button(0);
    mouse_nav.set_propagation_phase(gtk::PropagationPhase::Capture);
    mouse_nav.connect_pressed(move |gesture, _, _, _| match gesture.current_button() {
        8 => state_mouse_nav.go_back(),
        9 => state_mouse_nav.go_forward(),
        _ => {}
    });
    toolbar_view.add_controller(mouse_nav);

    let context_menu = gio::Menu::new();
    context_menu.append(Some("Open"), Some("win.open"));
    context_menu.append(Some("Open in New Tab"), Some("win.open-in-new-tab"));
    context_menu.append(Some("Open With\u{2026}"), Some("win.open-with"));

    let clipboard_section = gio::Menu::new();
    clipboard_section.append(Some("Cut"), Some("win.cut"));
    clipboard_section.append(Some("Copy"), Some("win.copy"));
    clipboard_section.append(Some("Paste"), Some("win.paste"));
    clipboard_section.append(Some("Duplicate"), Some("win.duplicate"));
    clipboard_section.append(Some("Copy To\u{2026}"), Some("win.copy-to"));
    clipboard_section.append(Some("Move To\u{2026}"), Some("win.move-to"));
    clipboard_section.append(Some("Copy Path"), Some("win.copy-path"));
    clipboard_section.append(Some("Copy Name"), Some("win.copy-name"));
    context_menu.append_section(None, &clipboard_section);

    let undo_redo_section = gio::Menu::new();
    undo_redo_section.append(Some("Undo"), Some("win.undo"));
    undo_redo_section.append(Some("Redo"), Some("win.redo"));
    context_menu.append_section(None, &undo_redo_section);

    let modify_section = gio::Menu::new();
    modify_section.append(Some("Rename"), Some("win.rename"));
    modify_section.append(Some("Bulk Rename\u{2026}"), Some("win.bulk-rename"));
    modify_section.append(Some("Delete"), Some("win.delete"));
    modify_section.append(Some("Delete Permanently"), Some("win.delete-permanent"));
    context_menu.append_section(None, &modify_section);

    let selection_section = gio::Menu::new();
    selection_section.append(
        Some("Select by Pattern\u{2026}"),
        Some("win.select-pattern"),
    );
    selection_section.append(Some("Invert Selection"), Some("win.invert-selection"));
    selection_section.append(
        Some("Select All of Same Type"),
        Some("win.select-same-type"),
    );
    context_menu.append_section(None, &selection_section);

    let new_section = gio::Menu::new();
    new_section.append(Some("New Folder"), Some("win.new-folder"));
    new_section.append(Some("New File"), Some("win.new-file"));
    new_section.append(Some("Create Link"), Some("win.create-link"));
    new_section.append(Some("Open Terminal Here"), Some("win.open-terminal"));
    context_menu.append_section(None, &new_section);

    let properties_section = gio::Menu::new();
    properties_section.append(Some("Toggle Starred"), Some("win.toggle-starred"));
    properties_section.append(Some("Properties"), Some("win.properties"));
    context_menu.append_section(None, &properties_section);

    let organize_menu_section = gio::Menu::new();
    organize_menu_section.append(Some("Organize Now"), Some("win.organize-now"));
    organize_menu_section.append(Some("Disk Usage\u{2026}"), Some("win.disk-usage"));
    context_menu.append_section(None, &organize_menu_section);

    let archive_section = gio::Menu::new();
    archive_section.append(Some("Extract Here"), Some("win.extract-archive"));
    let compress_menu = gio::Menu::new();
    compress_menu.append(Some("To Zip"), Some("win.compress::zip"));
    compress_menu.append(Some("To tar.gz"), Some("win.compress::targz"));
    compress_menu.append(Some("To 7z"), Some("win.compress::7z"));
    compress_menu.append(
        Some("With Password\u{2026}"),
        Some("win.compress-with-password"),
    );
    archive_section.append_submenu(Some("Compress"), &compress_menu);
    context_menu.append_section(None, &archive_section);

    // Custom Actions (Settings -> Custom Actions): unlike the Plugins
    // section below, these aren't gated by `is_first_tab` - they're plain
    // config data re-read fresh every dispatch, not bound to one `AppState`
    // at load time the way the Lua plugin system is, so every tab can
    // independently show and run them with zero extra bookkeeping.
    let custom_actions_section = gio::Menu::new();
    for action in state
        .config()
        .snapshot()
        .custom_actions
        .iter()
        .filter(|a| a.enabled)
    {
        let item = gio::MenuItem::new(Some(&action.name), None);
        item.set_action_and_target_value(Some("win.custom-action"), Some(&action.id.to_variant()));
        custom_actions_section.append_item(&item);
    }
    context_menu.append_section(None, &custom_actions_section);

    let custom_action_dispatch =
        gio::SimpleAction::new("custom-action", Some(glib::VariantTy::UINT64));
    let state_custom_action = state.clone();
    custom_action_dispatch.connect_activate(move |_, parameter| {
        let Some(action_id) = parameter.and_then(|v| v.get::<u64>()) else {
            return;
        };
        let Some(action) = state_custom_action
            .config()
            .snapshot()
            .custom_actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
        else {
            return;
        };
        let command = crate::core::custom_actions::substitute(
            &action.command,
            &state_custom_action.selected_paths(),
            &state_custom_action.current_dir(),
        );
        crate::core::runtime::RUNTIME.spawn(async move {
            if let Err(e) = crate::core::custom_actions::run(command).await {
                tracing::warn!("custom action failed to spawn: {e}");
            }
        });
    });
    action_group.add_action(&custom_action_dispatch);

    // Live, initially-empty section for plugin-registered context-menu
    // actions - appended now, before any plugin has loaded, so the
    // already-built `PopoverMenu` below picks up later mutations
    // automatically (`gio::Menu` is a live model). GTK hides empty
    // sections, so zero plugins registering a menu action means no visible
    // "Plugins" heading at all. Populated further down (first tab only -
    // see `is_first_tab`), once `plugin_manager.load_all` has run.
    let plugins_section = gio::Menu::new();
    context_menu.append_section(None, &plugins_section);

    let popover = gtk::PopoverMenu::from_model(Some(&context_menu));
    popover.set_parent(&column_view);

    crate::ui::file_view::attach_view_click_handling(
        &column_view,
        file_view_state_cell.clone(),
        &popover,
    );

    // Grid view gets its own `PopoverMenu` instance (a `gio::MenuModel` can
    // back more than one popover at once, but a `gtk::Widget` can't have
    // two parents) driven by the exact same `context_menu` model, so every
    // entry - including plugin-registered ones appended into
    // `plugins_section` further down - shows identically in both views.
    let grid_popover = gtk::PopoverMenu::from_model(Some(&context_menu));
    grid_popover.set_parent(&grid_view);

    crate::ui::file_view::attach_view_click_handling(
        &grid_view,
        file_view_state_cell.clone(),
        &grid_popover,
    );

    state.set_window(window);
    state.set_toast_overlay(&toast_overlay);
    // Must happen before any `sync_undo_actions`/`apply_group_for_current_dir`
    // call that's expected to have an effect: those resolve `win.undo`/
    // `win.redo`/`win.group-by` through this group, and `win.undo`/`win.redo`
    // are created *disabled* above, so without this they'd never turn on.
    state.set_action_group(&action_group);

    if is_first_tab {
        // Plugin system: discover and load `~/.config/Loom/plugins/*.lua`
        // now that `state` has a window (plugin dialogs need it as their
        // transient parent) and every action/menu above is wired up.
        // `Startup` is queued (not invoked synchronously - `emit` only ever
        // enqueues + idle-schedules a drain) so its hooks run at the top of
        // the main loop right after the window first appears. Only the
        // first tab does this - see this function's doc comment.
        let plugin_manager = crate::plugins::PluginManager::new();
        state.set_plugin_manager(plugin_manager.clone());
        plugin_manager.load_all(&state, &state.config());

        // One parameterized dispatcher action for every plugin menu action,
        // rather than N dynamically-named actions - no name-sanitization or
        // collision bookkeeping needed, a single guarded dispatch site, and
        // it matches this codebase's existing stateful-string action idiom
        // (see `group-by` above). The clicked action's `action_id` travels
        // as the action's target value, not baked into a detailed-action-
        // name string (`"win.plugin-action::id"`), since that syntax breaks
        // for any id containing characters outside GVariant's detailed-name
        // grammar.
        let plugin_action = gio::SimpleAction::new("plugin-action", Some(glib::VariantTy::STRING));
        let state_plugin_action = state.clone();
        let plugin_registry_for_dispatch = plugin_manager.registry();
        plugin_action.connect_activate(move |_, parameter| {
            let Some(action_id) = parameter.and_then(|v| v.str()) else {
                return;
            };
            let ctx = crate::plugins::MenuContext {
                selected: state_plugin_action.selected_paths(),
                current_dir: state_plugin_action.current_dir(),
            };
            plugin_registry_for_dispatch.dispatch_menu_action(action_id, &ctx);
        });
        action_group.add_action(&plugin_action);

        // Populate the "Plugins" context-menu section built earlier, now
        // that every plugin's `setup()` has run and therefore registered
        // every menu action it's ever going to (see
        // `PluginRegistry::menu_snapshot`'s doc comment).
        // `set_action_and_target_value`, not the `"win.plugin-action::id"`
        // detailed-name string form, so `action_id` can safely contain
        // arbitrary characters.
        for (action_id, label) in plugin_manager.registry().menu_snapshot() {
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(
                Some("win.plugin-action"),
                Some(&action_id.to_variant()),
            );
            plugins_section.append_item(&item);
        }

        // Custom columns (Phase 5): appended once, now that every plugin's
        // `setup()` has registered every column it's ever going to
        // (`columns_snapshot` is a one-time snapshot, same "must register
        // in setup()" contract as the menu snapshot above). No sorter/id is
        // attached - see `ui::file_view::append_plugin_column`'s doc
        // comment - so these can never interfere with the three built-in
        // columns' sorting or grouping.
        for (column_id, title) in plugin_manager.registry().columns_snapshot() {
            crate::ui::file_view::append_plugin_column(
                &column_view,
                plugin_manager.registry(),
                column_id,
                &title,
                state.config(),
            );
        }

        plugin_manager.emit(
            crate::plugins::EventKind::Startup,
            crate::plugins::EventPayload::None,
        );
    }

    toolbar_view.insert_action_group("win", Some(&action_group));

    // Focus the file list, not whatever header/toolbar widget happens to
    // come first in the focus chain. Without this, arrow-key navigation,
    // Enter-to-open and type-ahead do nothing until the user clicks a row,
    // and any shortcut the focused `gtk::Entry` binds itself (Ctrl+C/X/V/A,
    // Delete) gets consumed by the entry before reaching the window's
    // accelerators. Deferred to an idle callback because the widgets aren't
    // mapped yet at this point in `build_tab` and `grab_focus` on an
    // unmapped widget is a no-op.
    let column_view_for_focus = column_view.clone();
    glib::source::idle_add_local_once(move || {
        column_view_for_focus.grab_focus();
    });

    (toolbar_view.upcast::<gtk::Widget>(), state)
}

fn entry_from_path(path: &std::path::Path) -> Option<crate::core::fs_model::FileEntry> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(path).ok()?;
    Some(crate::core::fs_model::FileEntry {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        path: path.to_path_buf(),
        is_dir: metadata.is_dir(),
        size: metadata.len(),
        modified: metadata.modified().ok(),
        mode: metadata.mode() & 0o7777,
        uid: metadata.uid(),
        gid: metadata.gid(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Pins down the GTK behavior `install_selected_tab_actions` exists to
    /// work around, because it isn't obvious from the API and getting it
    /// wrong silently breaks every keyboard shortcut in the app with no
    /// error anywhere.
    ///
    /// `gtk_application_set_accels_for_action("win.…")` activates the named
    /// action **from the window root**, and action lookup only ever walks
    /// *up* the widget tree. So a `"win"` group inserted on a descendant
    /// (which is what `build_tab` does, for the per-tab popovers and menus)
    /// is reachable from that descendant but not from the window - menus
    /// work, accelerators don't. Installing the selected tab's group on the
    /// window too is what fixes it.
    ///
    /// Routed through `run_on_gtk_test_thread` and self-skipping without a
    /// display, per this crate's convention for GTK-touching tests - see
    /// that function's doc comment for why calling `gtk::init()` directly
    /// would crash the whole test binary.
    #[test]
    fn win_actions_are_only_reachable_from_the_window_once_installed_on_it() {
        let ran = crate::plugins::registry::run_on_gtk_test_thread(|| {
            let fired = Rc::new(Cell::new(false));
            let group = gio::SimpleActionGroup::new();
            let action = gio::SimpleAction::new("delete", None);
            let fired_for_action = fired.clone();
            action.connect_activate(move |_, _| fired_for_action.set(true));
            group.add_action(&action);

            let child = gtk::Box::new(gtk::Orientation::Vertical, 0);
            child.insert_action_group("win", Some(&group));
            let window = gtk::Window::new();
            window.set_child(Some(&child));

            // Reachable from the widget the group was inserted on...
            assert!(
                child.activate_action("win.delete", None).is_ok(),
                "the tab's own subtree must still resolve win.* (context menus rely on this)"
            );
            assert!(fired.get());

            // ...but NOT from the window root, which is where accelerator
            // dispatch starts. This is the whole bug.
            fired.set(false);
            assert!(
                window.activate_action("win.delete", None).is_err(),
                "a win.* group on a descendant must not be reachable from the window - \
                 if this ever starts passing, install_selected_tab_actions is redundant"
            );
            assert!(!fired.get());

            // Installing it on the window as well is what makes the
            // accelerator path work.
            window.insert_action_group("win", Some(&group));
            assert!(window.activate_action("win.delete", None).is_ok());
            assert!(fired.get());
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }
}
