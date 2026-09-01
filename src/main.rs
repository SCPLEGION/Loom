use gio::ApplicationFlags;
use libadwaita as adw;
use libadwaita::prelude::*;

mod core;
mod plugins;
mod ui;

fn main() -> glib::ExitCode {
    // Nothing else in this codebase initializes a tracing subscriber, so
    // every `tracing::info!`/`warn!`/`error!` call anywhere (existing or
    // new, including the whole plugin system) is otherwise silently
    // dropped. Must run before anything else logs. Respects `RUST_LOG`
    // (e.g. `RUST_LOG=info`).
    tracing_subscriber::fmt::init();

    // adw::Application (not gtk::Application) so libadwaita's style manager
    // and adaptive widgets (ToolbarView, StatusPage, ...) initialize correctly.
    let app = adw::Application::builder()
        .application_id("io.github.scplegion.Loom")
        .flags(ApplicationFlags::empty())
        .build();

    let start_dir = std::env::args()
        .nth(1)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            directories::BaseDirs::new()
                .map(|b| b.home_dir().to_path_buf())
                .unwrap_or_else(|| std::path::PathBuf::from("."))
        });

    app.connect_activate(move |app| {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        let config = std::rc::Rc::new(crate::core::config::ConfigStore::load_or_default());
        let snapshot = config.snapshot();
        ui::theme::apply_theme(snapshot.settings.theme.as_deref(), &snapshot.custom_themes);
        let folder_db = crate::core::folder_db::FolderDb::open_default()
            .ok()
            .map(std::rc::Rc::new);
        let index_db = crate::core::index_db::IndexDb::open_default()
            .ok()
            .map(std::rc::Rc::new);
        // `Arc`, not `Rc`, unlike the two above: this one is read and
        // written exclusively from tokio blocking tasks, so it has to be
        // `Send + Sync` - see `core::path_index`'s doc comment for why it's
        // the one database in this app that deliberately doesn't live on the
        // GTK main thread.
        let path_index = crate::core::path_index::PathIndexDb::open_default()
            .ok()
            .map(std::sync::Arc::new);
        ui::window::build_window(
            app,
            start_dir.clone(),
            config.clone(),
            crate::core::app_state::Stores {
                folder_db,
                index_db,
                path_index,
            },
        );
    });

    // run_with_args(&[]) so GApplication's default command-line handling doesn't
    // try to interpret our start-dir positional arg as a file to open (we parse
    // std::env::args() ourselves above for that).
    app.run_with_args(&[] as &[&str])
}
