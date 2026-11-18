use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub name: String,
    pub path: PathBuf,
    pub order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MatchKind {
    Extensions(Vec<String>),
    MimePrefixes(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryRule {
    pub id: u64,
    pub name: String,
    pub match_kind: MatchKind,
    pub color: Option<String>,
    pub icon_name: Option<String>,
    pub enabled: bool,
    pub auto_organize: bool,
    pub target_subfolder: String,
    pub order: i32,
}

/// A user-defined context-menu entry that runs a shell command - the same
/// capability as Thunar's "Custom Actions" (see `docs/comparison.md`),
/// without needing to write a Lua plugin. Run via `sh -c` (supports pipes,
/// `&&`, multiple commands - same as Thunar's own implementation), not a
/// bare program+args list. `%f`/`%d` placeholders are substituted by
/// `ui::window`'s dispatcher immediately before spawning - see its doc
/// comment for why they're shell-quoted there, not here (this struct is
/// just the stored template, quoting is a spawn-time concern).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomAction {
    pub id: u64,
    pub name: String,
    pub command: String,
    pub enabled: bool,
    pub order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub watcher_debounce_ms: u64,
    pub use_smart_default_sort: bool,
    pub index_roots: Vec<PathBuf>,
    pub index_config_extensions: Vec<String>,
    pub index_max_config_bytes: u64,
    // Global (not per-folder) row-density toggle for the "compact view"
    // feature: controls row height/padding and icon size together across
    // the whole app. Grouping (per-folder) lives in folder_db::GroupBy
    // instead, since it's remembered per directory, not globally.
    pub compact_view: bool,
    // Plugin ids (file stem of their `.lua` file) the user has disabled from
    // the Settings "Plugins" page. `#[serde(default)]` is load-bearing: this
    // field did not exist before the plugin system, so every config.json
    // written before this change lacks it entirely - without `default`,
    // `serde_json::from_str::<Config>` would fail on every one of those
    // existing files and `ConfigStore::load_or_default` would silently fall
    // back to `Config::default()`, discarding the user's bookmarks and
    // category rules on their very next launch.
    #[serde(default)]
    pub disabled_plugins: Vec<String>,
    // Ids ("type"/"permissions"/"owner"/"group") of optional list-view
    // columns currently shown, beyond the always-visible Name/Size/
    // Modified - global, not per-folder, matching `compact_view` above.
    // `#[serde(default)]` for the same reason as `disabled_plugins`: this
    // field is newer than the config format, so every config.json written
    // before it lacks it entirely.
    #[serde(default)]
    pub visible_columns: Vec<String>,
    // Recently-used "Connect to Server" addresses, most recent first, capped
    // at `NETWORK_HISTORY_LIMIT` entries by `ui::connect_server_dialog`.
    // `#[serde(default)]` for the same reason as `disabled_plugins` above:
    // newer than the config format, so pre-existing config.json files lack
    // it entirely.
    #[serde(default)]
    pub network_history: Vec<String>,
    // Optional custom GTK CSS theme id ("scp-legion"/"minimal" - see
    // `data/themes/`), loaded via `gtk::CssProvider` at startup
    // (`main.rs`) and re-applied live from Settings. `None` means the
    // system/libadwaita default - a custom theme is opt-in, never forced.
    // `#[serde(default)]` for the same reason as the fields above: newer
    // than the config format.
    #[serde(default)]
    pub theme: Option<String>,
    // Accent color ("#rrggbb") used by the "system-accent" theme mode.
    #[serde(default)]
    pub accent_color: Option<String>,
    // When true, `theme_light`/`theme_dark` are applied according to the
    // system color scheme instead of the single `theme` id.
    #[serde(default)]
    pub theme_follow_system: bool,
    #[serde(default)]
    pub theme_light: Option<String>,
    #[serde(default)]
    pub theme_dark: Option<String>,
    // Directory names the quick-open indexer never descends into, on top of
    // the blanket "skip hidden directories" rule. These are the non-hidden
    // package-manager/build trees that dominate a developer's home
    // directory - a single `node_modules` can hold more files than every
    // document the user has ever created.
    //
    // `#[serde(default = ...)]` for the same reason as every field above,
    // and it must be a *named* default rather than `#[serde(default)]`:
    // deserializing an older config.json has to produce the real exclusion
    // list, not an empty `Vec`, or the upgrade silently reintroduces the
    // unbounded walk this exists to prevent.
    #[serde(default = "default_index_exclude_names")]
    pub index_exclude_names: Vec<String>,
    // Hard ceiling on indexed paths. Not a tuning knob so much as a
    // backstop: without it a pathological tree (a huge mounted share under
    // an index root) grows the index without limit.
    #[serde(default = "default_index_max_paths")]
    pub index_max_paths: u64,
    // Ceilings on the *content* index (the small config files whose text is
    // searchable from Quick Open). Every stored byte is a byte the
    // content-search `LIKE` scan has to walk, so these bound search latency
    // as much as they bound disk use.
    #[serde(default = "default_index_max_config_files")]
    pub index_max_config_files: usize,
    #[serde(default = "default_index_max_config_total_bytes")]
    pub index_max_config_total_bytes: u64,
    // View toggles, all global (not per-folder) like `compact_view`. Each
    // is newer than the config format, so `#[serde(default...)]` is
    // load-bearing for the same reason as every field above.
    //
    // Dotfiles hidden by default, matching Nautilus/Thunar.
    #[serde(default)]
    pub show_hidden: bool,
    // Directories sorted before files. A *named* default (true): an old
    // config.json must keep today's behavior, not silently flip it.
    #[serde(default = "default_folders_first")]
    pub folders_first: bool,
    // Zoom step for icon/thumbnail size; 0 = normal. Clamped to
    // `ZOOM_MIN..=ZOOM_MAX` by `AppState::set_zoom_level`.
    #[serde(default)]
    pub zoom_level: i32,
    // Terminal for "Open Terminal Here": a program name/path, optionally
    // followed by fixed arguments, split on whitespace into argv and run
    // with the directory as working dir (no shell, so no quoting). `None`
    // auto-detects - see `core::terminal`. Newer than the config format, so
    // `#[serde(default)]` is load-bearing.
    #[serde(default)]
    pub terminal_command: Option<String>,
    // Window geometry, saved on close-request. 0 = never saved (use the
    // built-in default size). All newer than the config format, so
    // `#[serde(default)]` is load-bearing.
    #[serde(default)]
    pub window_width: i32,
    #[serde(default)]
    pub window_height: i32,
    #[serde(default)]
    pub window_maximized: bool,
    // Reopen last session's tabs at startup (unless a CLI path was given).
    // A *named* default (true) so an old config.json gets the feature on.
    #[serde(default = "default_restore_session")]
    pub restore_session: bool,
    #[serde(default)]
    pub session_tabs: Vec<PathBuf>,
    #[serde(default)]
    pub session_active_tab: usize,
}

fn default_restore_session() -> bool {
    true
}

pub const ZOOM_MIN: i32 = -2;
pub const ZOOM_MAX: i32 = 3;

fn default_folders_first() -> bool {
    true
}

fn default_index_exclude_names() -> Vec<String> {
    [
        "node_modules",
        "target",
        "__pycache__",
        "venv",
        ".venv",
        ".git",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn default_index_max_paths() -> u64 {
    500_000
}

fn default_index_max_config_files() -> usize {
    5_000
}

fn default_index_max_config_total_bytes() -> u64 {
    32 * 1024 * 1024
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            watcher_debounce_ms: 500,
            use_smart_default_sort: true,
            // Kept empty here (no directory lookups in a pure Default impl) -
            // ConfigStore::load_or_default fills this with the user's home
            // directory when it's still empty after load, so a real default
            // ("index the whole home directory") only ever materializes at
            // load time, not construction time.
            index_roots: Vec::new(),
            index_config_extensions: vec![
                "json".to_string(),
                "toml".to_string(),
                "yaml".to_string(),
                "yml".to_string(),
                "ini".to_string(),
                "conf".to_string(),
                "cfg".to_string(),
                "env".to_string(),
            ],
            index_max_config_bytes: 131_072,
            compact_view: false,
            disabled_plugins: Vec::new(),
            visible_columns: Vec::new(),
            network_history: Vec::new(),
            theme: None,
            accent_color: None,
            theme_follow_system: false,
            theme_light: None,
            theme_dark: None,
            index_exclude_names: default_index_exclude_names(),
            index_max_paths: default_index_max_paths(),
            index_max_config_files: default_index_max_config_files(),
            index_max_config_total_bytes: default_index_max_config_total_bytes(),
            show_hidden: false,
            folders_first: true,
            zoom_level: 0,
            terminal_command: None,
            window_width: 0,
            window_height: 0,
            window_maximized: false,
            restore_session: true,
            session_tabs: Vec::new(),
            session_active_tab: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    pub bookmarks: Vec<Bookmark>,
    pub category_rules: Vec<CategoryRule>,
    pub settings: Settings,
    pub next_rule_id: u64,
    // `#[serde(default)]` is load-bearing on both fields - same reasoning
    // as `Settings::disabled_plugins`: these didn't exist before Custom
    // Actions, so every config.json written before this change lacks them,
    // and without `default` every one of those files would fail to parse
    // and silently reset to `Config::default()` on next launch.
    #[serde(default)]
    pub custom_actions: Vec<CustomAction>,
    #[serde(default = "default_next_custom_action_id")]
    pub next_custom_action_id: u64,
    // Individually-starred files/folders (Thunar/Nautilus "Starred" parity,
    // see `docs/comparison.md`) - deliberately a plain `Vec<PathBuf>`, not a
    // `Bookmark`-style struct with a user-editable name/order: starring is a
    // quick toggle on an existing file, not a curated, renamable, reorderable
    // list the way Bookmarks (folder shortcuts) is. `#[serde(default)]` for
    // the same reason as `custom_actions` above.
    #[serde(default)]
    pub starred: Vec<PathBuf>,
    // Same `#[serde(default)]` reasoning as `custom_actions`/`starred` above:
    // these fields didn't exist before the custom-theme creator, so old
    // config.json files lack them and must not fail to parse.
    #[serde(default)]
    pub custom_themes: Vec<crate::core::theme::CustomTheme>,
    #[serde(default = "default_next_custom_theme_id")]
    pub next_custom_theme_id: u64,
}

fn default_next_custom_action_id() -> u64 {
    1
}

fn default_next_custom_theme_id() -> u64 {
    1
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: 1,
            bookmarks: Vec::new(),
            category_rules: Vec::new(),
            settings: Settings::default(),
            next_rule_id: 1,
            custom_actions: Vec::new(),
            next_custom_action_id: 1,
            starred: Vec::new(),
            custom_themes: Vec::new(),
            next_custom_theme_id: 1,
        }
    }
}

/// Resolves `~/.config/Loom` - the same `ProjectDirs` triple used
/// throughout this codebase (`ConfigStore::load_or_default`,
/// `FolderDb`/`IndexDb`'s data dir, `PathIndexDb`'s cache dir). Exposed as a
/// free function so callers that just need the path - `plugins_dir` below,
/// and `main.rs`'s `--config-dir`/`--data-dir`/`--cache-dir` QoL flags -
/// don't need a loaded `ConfigStore` in hand.
pub fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
        .map(|proj_dirs| proj_dirs.config_dir().to_path_buf())
}

/// Resolves `~/.config/Loom/plugins`. Kept as a free function (rather than a
/// `ConfigStore` method) so `PluginManager::load_all` can call it without
/// needing a loaded `ConfigStore` in hand.
pub fn plugins_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("plugins"))
}

/// Resolves the data directory `FolderDb`/`IndexDb` open their SQLite files
/// in (`~/.local/share/Loom` on most Linux systems) - exposed for
/// `main.rs`'s `--data-dir` QoL flag.
pub fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
        .map(|proj_dirs| proj_dirs.data_dir().to_path_buf())
}

/// Resolves the cache directory `PathIndexDb` opens its SQLite file in
/// (`~/.cache/Loom` on most Linux systems) - exposed for `main.rs`'s
/// `--cache-dir` QoL flag.
pub fn cache_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("io.github.scplegion", "", "Loom")
        .map(|proj_dirs| proj_dirs.cache_dir().to_path_buf())
}

/// `config.json.corrupt-<unix seconds>` next to `path`, never an existing
/// file (a second corrupt load in the same second gets a `-N` suffix).
fn corrupt_backup_path(path: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let base = path.with_file_name(format!("config.json.corrupt-{secs}"));
    std::iter::once(base.clone())
        .chain((1..).map(|n| path.with_file_name(format!("config.json.corrupt-{secs}-{n}"))))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap_or(base)
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Reads and parses `path`; any failure yields `Config::default()`. A file
/// that exists but can't be read or parsed is moved aside first (see
/// `corrupt_backup_path`).
fn read_config(path: &Path) -> Config {
    let error = match std::fs::read_to_string(path) {
        Ok(contents) => match serde_json::from_str::<Config>(&contents) {
            Ok(config) => return config,
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Config::default(),
        Err(e) => e.to_string(),
    };
    tracing::warn!("Failed to load config file {:?}: {}", path, error);
    // Move the unusable file aside: the next `update()` writes the defaults
    // over `path`, and without this the user's bookmarks, rules and themes
    // would be gone for good instead of recoverable by hand.
    let backup = corrupt_backup_path(path);
    match std::fs::rename(path, &backup) {
        Ok(()) => tracing::warn!("Kept the unusable config as {:?}", backup),
        Err(e) => tracing::error!("Failed to back up unusable config to {:?}: {}", backup, e),
    }
    Config::default()
}

pub struct ConfigStore {
    path: PathBuf,
    inner: RefCell<Rc<Config>>,
}

impl ConfigStore {
    pub fn load_or_default() -> Self {
        let proj_dirs = directories::ProjectDirs::from("io.github.scplegion", "", "Loom");

        match proj_dirs {
            Some(proj_dirs) => {
                let config_dir = proj_dirs.config_dir();
                if let Err(e) = std::fs::create_dir_all(config_dir) {
                    tracing::warn!("Failed to create config directory {:?}: {}", config_dir, e);
                }

                let path = config_dir.join("config.json");

                let mut config = read_config(&path);

                if config.settings.index_roots.is_empty()
                    && let Some(home) =
                        directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
                {
                    config.settings.index_roots.push(home);
                }

                ConfigStore {
                    path,
                    inner: RefCell::new(Rc::new(config)),
                }
            }
            None => {
                let path = PathBuf::from(".").join("config.json");
                let mut config = Config::default();
                if let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
                {
                    config.settings.index_roots.push(home);
                }
                ConfigStore {
                    path,
                    inner: RefCell::new(Rc::new(config)),
                }
            }
        }
    }

    pub fn snapshot(&self) -> Rc<Config> {
        self.inner.borrow().clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut Config)) {
        let mut config = (**self.inner.borrow()).clone();
        f(&mut config);
        *self.inner.borrow_mut() = Rc::new(config);

        let new_config = self.inner.borrow().clone();
        let json = match serde_json::to_string_pretty(&*new_config) {
            Ok(json) => json,
            Err(e) => {
                tracing::error!("Failed to serialize config: {}", e);
                return;
            }
        };

        let tmp_path = self.path.with_file_name("config.json.tmp");

        // fsync before the rename: otherwise a crash or power loss can leave
        // a renamed-but-empty config.json behind (ext4/btrfs delayed
        // allocation), which then fails to parse on the next launch.
        if let Err(e) = write_synced(&tmp_path, json.as_bytes()) {
            tracing::error!("Failed to write temp config file {:?}: {}", tmp_path, e);
            return;
        }

        if let Err(e) = std::fs::rename(&tmp_path, &self.path) {
            tracing::error!(
                "Failed to rename temp config file to {:?}: {}",
                self.path,
                e
            );
        }
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn unparseable_config_is_moved_aside_not_left_to_be_overwritten() {
        let dir = std::env::temp_dir().join(format!("loom_config_corrupt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ not json").unwrap();

        let config = read_config(&path);
        assert!(config.bookmarks.is_empty());
        assert!(
            !path.exists(),
            "the corrupt file must not stay where update() writes"
        );
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("config.json.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.join(&backups[0])).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn missing_config_yields_defaults_without_creating_anything() {
        let dir = std::env::temp_dir().join(format!("loom_config_missing_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = read_config(&dir.join("config.json"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[cfg(test)]
mod view_setting_tests {
    use super::*;

    /// A config.json written before the view toggles existed must still
    /// parse, with `folders_first` keeping its historical `true`.
    #[test]
    fn config_without_view_settings_gets_their_defaults() {
        let mut value = serde_json::to_value(Settings::default()).unwrap();
        let map = value.as_object_mut().unwrap();
        for key in ["show_hidden", "folders_first", "zoom_level"] {
            map.remove(key);
        }
        let settings: Settings = serde_json::from_value(value).unwrap();
        assert!(!settings.show_hidden);
        assert!(settings.folders_first);
        assert_eq!(settings.zoom_level, 0);
    }
}

#[cfg(test)]
mod theme_setting_tests {
    use super::*;

    /// A config.json written before the theme rework must still parse.
    #[test]
    fn config_without_new_theme_fields_deserializes() {
        let mut value = serde_json::to_value(Settings::default()).unwrap();
        let map = value.as_object_mut().unwrap();
        for key in [
            "accent_color",
            "theme_follow_system",
            "theme_light",
            "theme_dark",
        ] {
            map.remove(key);
        }
        let settings: Settings = serde_json::from_value(value).unwrap();
        assert!(!settings.theme_follow_system);
        assert!(settings.accent_color.is_none());
        assert!(settings.theme_light.is_none() && settings.theme_dark.is_none());
    }

    /// A stored custom theme without `scheme` still parses (Auto).
    #[test]
    fn custom_theme_without_scheme_deserializes() {
        let json = r##"{"id":1,"name":"x","bg":"#000000","bg_alt":"#000000","surface":"#000000","border":"#000000","fg":"#ffffff","fg_muted":"#ffffff","accent":"#ffffff","warning":"#ffffff","destructive":"#ffffff","corner_radius":4,"monospace":false}"##;
        let t: crate::core::theme::CustomTheme = serde_json::from_str(json).unwrap();
        assert_eq!(t.scheme, crate::core::theme::ThemeScheme::Auto);
    }
}
