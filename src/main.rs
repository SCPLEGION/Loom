use gio::ApplicationFlags;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::PathBuf;

mod core;
mod plugins;
mod ui;

const HELP: &str = "\
loom [OPTIONS] [DIR]

Native GTK4/libadwaita file manager.

Arguments:
  [DIR]            Directory (or file - its containing folder is opened
                    instead) to open on launch. Defaults to $HOME. Relative
                    paths are resolved against the current directory; a
                    leading `~` is expanded even when no shell does it for
                    you (e.g. a .desktop file's Exec= line).

Options:
  --plugins-dir     Open the plugins directory (~/.config/Loom/plugins)
  --config-dir      Open the config directory (~/.config/Loom)
  --data-dir        Open the data directory (folder/index databases)
  --cache-dir       Open the cache directory (path index)
  -h, --help        Print this help and exit
  -V, --version     Print the version and exit
";

fn default_start_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolves a user-supplied positional argument to a directory to open:
/// expands `~`, resolves relative paths against the launch `cwd`, and falls
/// back to the containing directory if the argument names a file rather
/// than a directory (so `loom some/file.txt` opens the folder it lives in
/// instead of handing `AppState` a path `reload()` can't read as a
/// directory). An argument that resolves to neither a file nor a directory
/// is reported on stderr and treated the same as no argument at all.
fn resolve_dir_arg(raw: &str) -> PathBuf {
    let expanded = crate::core::paths::expand_tilde(raw);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&expanded))
            .unwrap_or(expanded)
    };
    let resolved = absolute.canonicalize().unwrap_or(absolute);
    if resolved.is_dir() {
        resolved
    } else if resolved.is_file() {
        resolved
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or(resolved)
    } else {
        eprintln!("loom: {raw}: no such file or directory, opening $HOME instead");
        default_start_dir()
    }
}

/// Resolves one of the `--*-dir` QoL shortcuts, creating the directory if it
/// doesn't exist yet - mirrors the defensive `create_dir_all` every module
/// that owns one of these directories already does at its own open time
/// (see `core::config::ConfigStore::load_or_default`,
/// `core::folder_db`/`core::index_db`'s data dir,
/// `core::path_index`'s cache dir), so e.g. `--plugins-dir` opens a real,
/// existing folder even before the plugin manager has had a chance to
/// create it itself.
fn resolve_special_dir(flag: &str, dir: Option<PathBuf>) -> PathBuf {
    match dir {
        Some(dir) => {
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("loom: failed to create {flag} directory {dir:?}: {e}");
            }
            dir
        }
        None => {
            eprintln!("loom: could not resolve {flag} on this system, opening $HOME instead");
            default_start_dir()
        }
    }
}

/// Parses `argv[1..]` into the directory Loom should open on launch. Flags
/// and the positional `[DIR]` argument can appear in any order; if several
/// are given, the last one wins (matching how most CLI tools resolve
/// conflicting options at the same position) rather than erroring out.
/// `-h`/`--help` and `-V`/`--version` print and exit immediately, before any
/// GTK/adwaita state is touched.
///
/// Returns `None` when no directory was requested, which lets the window
/// restore the previous session instead of opening $HOME.
fn parse_start_dir(args: impl Iterator<Item = String>) -> Option<PathBuf> {
    let mut start_dir = None;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("loom {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--plugins-dir" => {
                start_dir = Some(resolve_special_dir(
                    "--plugins-dir",
                    crate::core::config::plugins_dir(),
                ));
            }
            "--config-dir" => {
                start_dir = Some(resolve_special_dir(
                    "--config-dir",
                    crate::core::config::config_dir(),
                ));
            }
            "--data-dir" => {
                start_dir = Some(resolve_special_dir(
                    "--data-dir",
                    crate::core::config::data_dir(),
                ));
            }
            "--cache-dir" => {
                start_dir = Some(resolve_special_dir(
                    "--cache-dir",
                    crate::core::config::cache_dir(),
                ));
            }
            other => start_dir = Some(resolve_dir_arg(other)),
        }
    }
    start_dir
}

fn main() -> glib::ExitCode {
    // Nothing else in this codebase initializes a tracing subscriber, so
    // every `tracing::info!`/`warn!`/`error!` call anywhere (existing or
    // new, including the whole plugin system) is otherwise silently
    // dropped. Must run before anything else logs. Respects `RUST_LOG`
    // (e.g. `RUST_LOG=info`).
    tracing_subscriber::fmt::init();

    // Parsed (and, for -h/-V, exited on) before touching adwaita/GTK at all.
    let explicit_start_dir = parse_start_dir(std::env::args().skip(1));
    let start_dir = explicit_start_dir.clone().unwrap_or_else(default_start_dir);
    let restore_allowed = explicit_start_dir.is_none();

    // adw::Application (not gtk::Application) so libadwaita's style manager
    // and adaptive widgets (ToolbarView, StatusPage, ...) initialize correctly.
    let app = adw::Application::builder()
        .application_id("io.github.scplegion.Loom")
        .flags(ApplicationFlags::empty())
        .build();

    app.connect_activate(move |app| {
        let config = std::rc::Rc::new(crate::core::config::ConfigStore::load_or_default());
        let snapshot = config.snapshot();
        // Also picks the app-wide `adw::ColorScheme` to match `theme_id` -
        // see `ui::theme::apply_theme`'s doc comment.
        ui::theme::install_base_css();
        ui::theme::apply_config(&snapshot);
        ui::theme::init_watchers(config.clone());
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
            restore_allowed,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_dir_arg_falls_back_to_parent_for_a_file() {
        let dir = std::env::temp_dir().join(format!("loom-test-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.txt");
        std::fs::write(&file, b"hi").unwrap();

        let resolved = resolve_dir_arg(file.to_str().unwrap());
        assert_eq!(resolved, dir.canonicalize().unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_dir_arg_falls_back_to_home_for_missing_path() {
        let resolved = resolve_dir_arg("/definitely/does/not/exist/loom-test-missing");
        assert_eq!(resolved, default_start_dir());
    }

    #[test]
    fn resolve_special_dir_creates_missing_directory() {
        let base = std::env::temp_dir().join(format!("loom-test-special-{}", std::process::id()));
        let target = base.join("nested/plugins");

        let resolved = resolve_special_dir("--plugins-dir", Some(target.clone()));
        assert_eq!(resolved, target);
        assert!(target.is_dir());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_special_dir_falls_back_to_home_when_unresolvable() {
        let resolved = resolve_special_dir("--plugins-dir", None);
        assert_eq!(resolved, default_start_dir());
    }

    #[test]
    fn parse_start_dir_last_positional_wins() {
        let dir = std::env::temp_dir();
        let args = vec![
            "/definitely/does/not/exist/loom-test-a".to_string(),
            dir.to_str().unwrap().to_string(),
        ];
        assert_eq!(
            parse_start_dir(args.into_iter()),
            Some(dir.canonicalize().unwrap())
        );
    }

    #[test]
    fn parse_start_dir_defaults_to_home_with_no_args() {
        assert_eq!(parse_start_dir(std::iter::empty()), None);
    }
}
