use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

use gio::prelude::*;
use gtk::prelude::*;

use crate::core::app_state::AppState;
use crate::core::config::ConfigStore;
use crate::core::fs_model::{FileEntry, format_size};

/// Filled in by `window.rs` right after `AppState::new` returns - mirrors
/// `AppState::set_window`'s own "set after construction" pattern, since
/// `build_file_view` runs *before* `AppState::new` (it needs to hand back
/// the store/selection model that `AppState::new` takes as constructor
/// args). Drop targets silently no-op while this is still `None` rather
/// than panicking - the only window is the moment between `build_file_view`
/// returning and `window.rs` populating the cell, during which no drop can
/// physically occur yet since the widgets aren't on screen.
type StateCell = Rc<RefCell<Option<AppState>>>;

/// Per-file-view thumbnail cache: one `Rc<RefCell<...>>` is created once in
/// `name_factory` and shared by every bind() call for that view's lifetime.
/// Keyed by path, with (size, modified) stored alongside the texture so a
/// file that changes on disk gets re-decoded instead of showing a stale
/// thumbnail forever. `None` texture values are cached too - a file that
/// failed to decode (corrupt, unsupported subformat) isn't retried on every
/// scroll past it.
type ThumbnailCache =
    Rc<RefCell<HashMap<PathBuf, (u64, Option<SystemTime>, Option<gtk::gdk::Texture>)>>>;

// Bound worst-case synchronous decode cost for pathological inputs (huge
// TIFFs, RAW files misidentified as images, etc.) - everything larger just
// falls back to the symbolic icon instead of blocking the row bind.
const THUMBNAIL_MAX_BYTES: u64 = 20 * 1024 * 1024;
const THUMBNAIL_PX: i32 = 48;
// Grid view cells are much bigger than a list row, so their thumbnails
// decode at a larger size - a separate `ThumbnailCache` instance per view
// (see `grid_item_factory`) avoids the two sizes fighting over the same
// cache entries.
const GRID_THUMBNAIL_PX: i32 = 96;

/// Returns a decoded-and-scaled (to `size_px` square, aspect-preserved)
/// thumbnail texture for `entry`, or `None` if it's not a small-enough
/// recognized image or decoding failed. Synchronous and runs on the GTK
/// main thread at bind time - safe specifically because `from_file_at_scale`
/// decodes at reduced size (cheap) and the cache means each distinct file
/// is only ever decoded once per view.
// `gtk::gdk::Texture::for_pixbuf` is deprecated since GTK 4.20 with no
// behavior-identical replacement available in this binding version;
// migrating would require re-encoding through bytes and is out of scope
// for this lint-only pass.
#[allow(deprecated)]
fn image_thumbnail(
    cache: &ThumbnailCache,
    entry: &FileEntry,
    size_px: i32,
) -> Option<gtk::gdk::Texture> {
    if entry.size == 0 || entry.size > THUMBNAIL_MAX_BYTES {
        return None;
    }
    if let Some((cached_size, cached_modified, texture)) = cache.borrow().get(&entry.path)
        && *cached_size == entry.size
        && *cached_modified == entry.modified
    {
        return texture.clone();
    }
    let texture = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(&entry.path, size_px, size_px, true)
        .ok()
        .map(|pixbuf| gtk::gdk::Texture::for_pixbuf(&pixbuf));
    cache.borrow_mut().insert(
        entry.path.clone(),
        (entry.size, entry.modified, texture.clone()),
    );
    texture
}

fn setup_label(item: &glib::Object, halign: gtk::Align) {
    let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
    let label = gtk::Label::builder().halign(halign).build();
    list_item.set_child(Some(&label));
}

// Returns the still-owning BoxedAnyObject alongside the Label rather than an
// already-borrowed FileEntry: a Ref<'_, FileEntry> can't outlive the local
// BoxedAnyObject it borrows from, so callers borrow it themselves in-scope.
fn bound_item_label(item: &glib::Object) -> (glib::BoxedAnyObject, gtk::Label) {
    let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
    let boxed = list_item
        .item()
        .and_downcast::<glib::BoxedAnyObject>()
        .unwrap();
    let label = list_item.child().and_downcast::<gtk::Label>().unwrap();
    (boxed, label)
}

fn setup_name_item(item: &glib::Object, state_cell: StateCell) {
    let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    let image = gtk::Image::new();
    let label = gtk::Label::builder().halign(gtk::Align::Start).build();
    // Third child: a single-character "color dot" label used by category
    // rules (src/core/categorize.rs) to render a small colored indicator.
    // Left empty (no text) when the row has no matching rule / no color on
    // the matching rule, so it takes no visible space without needing
    // separate show/hide widget-visibility bookkeeping.
    let color_dot = gtk::Label::new(None);
    container.append(&image);
    container.append(&label);
    container.append(&color_dot);
    list_item.set_child(Some(&container));

    // Drag-out support: lets the user drag a file/folder row into another
    // application (file manager, browser upload, email attachment, chat
    // client, ...). Attached once here in setup - not bind - and reads the
    // row's *current* entry lazily at drag-start via the captured
    // `ListItem`: GTK recycles this container across many different rows as
    // the user scrolls, so capturing a path directly at setup time would
    // drag whatever file happened to be bound when the widget was first
    // created, not whatever's actually under the cursor at drag time.
    let drag_source = gtk::DragSource::new();
    drag_source.set_actions(gtk::gdk::DragAction::COPY);
    let list_item_for_drag = list_item.clone();
    drag_source.connect_prepare(move |_, _, _| {
        let boxed = list_item_for_drag
            .item()
            .and_downcast::<glib::BoxedAnyObject>()?;
        let entry = boxed.borrow::<FileEntry>();
        let file = gio::File::for_path(&entry.path);
        let file_list = gtk::gdk::FileList::from_array(&[file]);
        Some(gtk::gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    container.add_controller(drag_source);

    // Drop-to-move support: dropping files onto a folder row moves them
    // into that folder; dropping onto a non-folder row falls back to the
    // current directory, same as the general-background drop target
    // attached to the `ScrolledWindow` in `build_file_view`. Accepts every
    // `DragAction` the source offers (not just MOVE) - some apps only ever
    // declare COPY for their own dragged files, and this app always
    // performs a real filesystem move regardless of what the source
    // declared, so refusing non-MOVE-declaring sources would just reject
    // otherwise-perfectly-good drops for no benefit.
    let drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::all(),
    );
    let list_item_for_drop = list_item.clone();
    drop_target.connect_drop(move |_, value, _, _| {
        let Some(state) = state_cell.borrow().clone() else {
            return false;
        };
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let sources: Vec<PathBuf> = file_list.files().iter().filter_map(|f| f.path()).collect();
        if sources.is_empty() {
            return false;
        }
        let dest_dir = list_item_for_drop
            .item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|boxed| {
                let entry = boxed.borrow::<FileEntry>();
                if entry.is_dir {
                    entry.path.clone()
                } else {
                    state.current_dir()
                }
            })
            .unwrap_or_else(|| state.current_dir());
        state.move_paths_into(sources, dest_dir);
        true
    });
    container.add_controller(drop_target);
}

fn bound_name_item(
    item: &glib::Object,
) -> (glib::BoxedAnyObject, gtk::Image, gtk::Label, gtk::Label) {
    let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
    let boxed = list_item
        .item()
        .and_downcast::<glib::BoxedAnyObject>()
        .unwrap();
    let container = list_item.child().and_downcast::<gtk::Box>().unwrap();
    let image = container
        .first_child()
        .and_downcast::<gtk::Image>()
        .unwrap();
    let name_label = image.next_sibling().and_downcast::<gtk::Label>().unwrap();
    let color_dot = container.last_child().and_downcast::<gtk::Label>().unwrap();
    (boxed, image, name_label, color_dot)
}

/// Parses a `"#rrggbb"` (or `"rrggbb"`) hex color string into 8-bit RGB
/// components. Returns `None` on any malformed input rather than panicking
/// - category rule colors are free-form user/config input and must never
///   crash the row-bind path.
fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Applies the "compact view" row-density knob (global config setting) to a
/// single widget's top/bottom margins: 1px each when compact, 4px each when
/// comfortable (the previous, only, behavior). Must be called from every
/// bind() closure, not just setup(): GTK list items are recycled across many
/// different rows as the user scrolls, so a margin set on one bind is never
/// reset automatically - toggling the setting only takes visible effect on
/// currently-bound rows because `AppState::set_compact_view` forces a
/// re-render, but the value itself still has to be re-applied on every bind
/// or a recycled widget could keep a stale margin from its previous row.
fn apply_row_density(widget: &impl IsA<gtk::Widget>, compact: bool) {
    let margin = if compact { 1 } else { 4 };
    widget.set_margin_top(margin);
    widget.set_margin_bottom(margin);
}

fn name_factory(config: Rc<ConfigStore>, state_cell: StateCell) -> gtk::SignalListItemFactory {
    let thumbnail_cache: ThumbnailCache = Rc::new(RefCell::new(HashMap::new()));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| setup_name_item(item, state_cell.clone()));
    factory.connect_bind(move |_, item| {
        let (boxed, image, label, color_dot) = bound_name_item(item);
        let entry = boxed.borrow::<FileEntry>();
        let compact = config.snapshot().settings.compact_view;
        image.set_pixel_size(if compact { 14 } else { -1 });
        apply_row_density(&label, compact);

        if entry.is_dir {
            image.set_icon_name(Some("folder-symbolic"));
        } else {
            let (mut content_type, uncertain) =
                gio::content_type_guess(Some(&entry.name), None::<&[u8]>);
            if uncertain
                && let Ok(Some(kind)) = infer::get_from_path(&entry.path)
                && let Some(sniffed) = gio::content_type_from_mime_type(kind.mime_type())
            {
                content_type = sniffed;
            }
            let is_image = gio::content_type_get_mime_type(&content_type)
                .is_some_and(|mime| mime.starts_with("image/"));
            let thumbnail = if is_image {
                image_thumbnail(&thumbnail_cache, &entry, THUMBNAIL_PX)
            } else {
                None
            };
            match thumbnail {
                Some(texture) => image.set_paintable(Some(&texture)),
                None => {
                    let icon = gio::content_type_get_symbolic_icon(&content_type);
                    image.set_from_gicon(&icon);
                }
            }
        }
        image.set_icon_size(gtk::IconSize::Normal);
        let name = if entry.is_dir {
            format!("{}/", entry.name)
        } else {
            entry.name.clone()
        };
        label.set_label(&name);

        // Category rules (Phase 4): first enabled rule matching this entry,
        // by priority order. A matched rule's icon (if any) overrides the
        // is_dir/content-type icon above; its color (if any) renders as a
        // small "\u{25CF}" dot after the name.
        let config_snapshot = config.snapshot();
        let rule = crate::core::categorize::classify(&entry, &config_snapshot.category_rules);
        match rule
            .and_then(|r| r.color.as_deref())
            .and_then(parse_hex_color)
        {
            Some((r, g, b)) => {
                let attr_list = gtk::pango::AttrList::new();
                attr_list.insert(gtk::pango::AttrColor::new_foreground(
                    (r as u16) * 257,
                    (g as u16) * 257,
                    (b as u16) * 257,
                ));
                color_dot.set_attributes(Some(&attr_list));
                color_dot.set_label("\u{25CF}");
            }
            None => {
                color_dot.set_label("");
            }
        }
        if let Some(rule) = rule
            && let Some(icon_name) = &rule.icon_name
        {
            image.set_icon_name(Some(icon_name));
        }
    });
    factory
}

/// Grid/icon view cell: a vertical Box (big icon over a centered, wrapped
/// name label) rather than list view's horizontal icon-then-name row. Same
/// drag-out/drop-to-move design as `setup_name_item` - see its doc comment
/// for why both read the row's entry lazily via the captured `ListItem`
/// rather than at setup time (GTK recycles this container across many
/// different rows as the user scrolls).
fn setup_grid_item(item: &glib::Object, state_cell: StateCell) {
    let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();
    let image = gtk::Image::builder().pixel_size(GRID_THUMBNAIL_PX).build();
    let label = gtk::Label::builder()
        .halign(gtk::Align::Center)
        .justify(gtk::Justification::Center)
        .wrap(true)
        .max_width_chars(14)
        .lines(2)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    container.append(&image);
    container.append(&label);
    list_item.set_child(Some(&container));

    let drag_source = gtk::DragSource::new();
    drag_source.set_actions(gtk::gdk::DragAction::COPY);
    let list_item_for_drag = list_item.clone();
    drag_source.connect_prepare(move |_, _, _| {
        let boxed = list_item_for_drag
            .item()
            .and_downcast::<glib::BoxedAnyObject>()?;
        let entry = boxed.borrow::<FileEntry>();
        let file = gio::File::for_path(&entry.path);
        let file_list = gtk::gdk::FileList::from_array(&[file]);
        Some(gtk::gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    container.add_controller(drag_source);

    let drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::all(),
    );
    let list_item_for_drop = list_item.clone();
    drop_target.connect_drop(move |_, value, _, _| {
        let Some(state) = state_cell.borrow().clone() else {
            return false;
        };
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let sources: Vec<PathBuf> = file_list.files().iter().filter_map(|f| f.path()).collect();
        if sources.is_empty() {
            return false;
        }
        let dest_dir = list_item_for_drop
            .item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|boxed| {
                let entry = boxed.borrow::<FileEntry>();
                if entry.is_dir {
                    entry.path.clone()
                } else {
                    state.current_dir()
                }
            })
            .unwrap_or_else(|| state.current_dir());
        state.move_paths_into(sources, dest_dir);
        true
    });
    container.add_controller(drop_target);
}

fn bound_grid_item(item: &glib::Object) -> (glib::BoxedAnyObject, gtk::Image, gtk::Label) {
    let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
    let boxed = list_item
        .item()
        .and_downcast::<glib::BoxedAnyObject>()
        .unwrap();
    let container = list_item.child().and_downcast::<gtk::Box>().unwrap();
    let image = container
        .first_child()
        .and_downcast::<gtk::Image>()
        .unwrap();
    let label = image.next_sibling().and_downcast::<gtk::Label>().unwrap();
    (boxed, image, label)
}

/// Grid view intentionally skips category-rule icon/color overrides (no
/// room for a color dot in this layout) and uses full-color content-type
/// icons rather than list view's flat symbolic ones - bigger, more visually
/// distinct cells read better at grid-icon size, matching Nautilus's icon
/// view. `GtkGridView` has no `header-factory` (unlike `GtkColumnView` -
/// see `group_header_factory`), so "group by date" has no visual effect
/// here: rows still render in date-bucket order (grid view shares
/// `selection_model`/`sort_model` with the list view), just without section
/// headers to mark the boundaries.
fn grid_factory(state_cell: StateCell) -> gtk::SignalListItemFactory {
    let thumbnail_cache: ThumbnailCache = Rc::new(RefCell::new(HashMap::new()));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| setup_grid_item(item, state_cell.clone()));
    factory.connect_bind(move |_, item| {
        let (boxed, image, label) = bound_grid_item(item);
        let entry = boxed.borrow::<FileEntry>();

        if entry.is_dir {
            image.set_icon_name(Some("folder"));
        } else {
            let (mut content_type, uncertain) =
                gio::content_type_guess(Some(&entry.name), None::<&[u8]>);
            if uncertain
                && let Ok(Some(kind)) = infer::get_from_path(&entry.path)
                && let Some(sniffed) = gio::content_type_from_mime_type(kind.mime_type())
            {
                content_type = sniffed;
            }
            let is_image = gio::content_type_get_mime_type(&content_type)
                .is_some_and(|mime| mime.starts_with("image/"));
            let thumbnail = if is_image {
                image_thumbnail(&thumbnail_cache, &entry, GRID_THUMBNAIL_PX)
            } else {
                None
            };
            match thumbnail {
                Some(texture) => image.set_paintable(Some(&texture)),
                None => {
                    let icon = gio::content_type_get_icon(&content_type);
                    image.set_from_gicon(&icon);
                }
            }
        }
        let name = if entry.is_dir {
            format!("{}/", entry.name)
        } else {
            entry.name.clone()
        };
        label.set_label(&name);
    });
    factory
}

fn size_factory(config: Rc<ConfigStore>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::End));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        let entry = boxed.borrow::<FileEntry>();
        apply_row_density(&label, config.snapshot().settings.compact_view);

        let text = if entry.is_dir {
            "\u{2014}".to_string()
        } else {
            format_size(entry.size)
        };
        label.set_label(&text);
    });
    factory
}

fn modified_factory(config: Rc<ConfigStore>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::End));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        let entry = boxed.borrow::<FileEntry>();
        apply_row_density(&label, config.snapshot().settings.compact_view);

        let text = entry
            .modified
            .map(|modified| {
                chrono::DateTime::<chrono::Utc>::from(modified)
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        label.set_label(&text);
    });
    factory
}

/// Optional "Type" column (View > Columns), hidden by default. Same
/// `gio::content_type_guess` lookup the Properties dialog already uses for
/// its own Type row, so both agree on wording.
fn type_factory(config: Rc<ConfigStore>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::Start));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        let entry = boxed.borrow::<FileEntry>();
        apply_row_density(&label, config.snapshot().settings.compact_view);

        let text = if entry.is_dir {
            "Folder".to_string()
        } else {
            let (content_type, _uncertain) =
                gio::content_type_guess(Some(&entry.name), None::<&[u8]>);
            let description = gio::content_type_get_description(&content_type);
            if description.is_empty() {
                content_type.to_string()
            } else {
                description.to_string()
            }
        };
        label.set_label(&text);
    });
    factory
}

/// Optional "Permissions" column, hidden by default. `entry.mode` is
/// already populated for free from the same `std::fs::Metadata` fetched
/// during directory scanning - see `FileEntry::mode`'s doc comment.
fn permissions_factory(config: Rc<ConfigStore>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::Start));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        let entry = boxed.borrow::<FileEntry>();
        apply_row_density(&label, config.snapshot().settings.compact_view);

        label.set_label(&crate::core::fs_model::permissions_string(entry.mode));
    });
    factory
}

/// Optional "Owner" column, hidden by default. Resolves `entry.uid` via
/// `core::unix_users` (falls back to the raw numeric id if `/etc/passwd`
/// has no matching entry).
fn owner_factory(config: Rc<ConfigStore>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::Start));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        let entry = boxed.borrow::<FileEntry>();
        apply_row_density(&label, config.snapshot().settings.compact_view);

        label.set_label(&crate::core::unix_users::user_name(entry.uid));
    });
    factory
}

/// Optional "Group" column, hidden by default. Resolves `entry.gid` via
/// `core::unix_users` (falls back to the raw numeric id if `/etc/group`
/// has no matching entry).
fn group_factory(config: Rc<ConfigStore>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::Start));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        let entry = boxed.borrow::<FileEntry>();
        apply_row_density(&label, config.snapshot().settings.compact_view);

        label.set_label(&crate::core::unix_users::group_name(entry.gid));
    });
    factory
}

fn to_gtk_ordering(ordering: std::cmp::Ordering) -> gtk::Ordering {
    match ordering {
        std::cmp::Ordering::Less => gtk::Ordering::Smaller,
        std::cmp::Ordering::Equal => gtk::Ordering::Equal,
        std::cmp::Ordering::Greater => gtk::Ordering::Larger,
    }
}

// pub(crate), not private: core::app_state::apply_group_for_current_dir needs
// to reconstruct these when restoring column-click sorting after "group by
// date" is turned back off (see that function's doc comment).
pub(crate) fn default_sorter() -> gtk::CustomSorter {
    gtk::CustomSorter::new(|a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        let ordering = match entry_b.is_dir.cmp(&entry_a.is_dir) {
            std::cmp::Ordering::Equal => natord::compare_ignore_case(&entry_a.name, &entry_b.name),
            other => other,
        };
        to_gtk_ordering(ordering)
    })
}

pub(crate) fn size_sorter() -> gtk::CustomSorter {
    gtk::CustomSorter::new(|a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        to_gtk_ordering(entry_a.size.cmp(&entry_b.size))
    })
}

pub(crate) fn modified_sorter() -> gtk::CustomSorter {
    gtk::CustomSorter::new(|a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        to_gtk_ordering(entry_a.modified.cmp(&entry_b.modified))
    })
}

/// Maps a `fs_model::date_bucket_label` string to a small integer sort rank
/// so date buckets order as Today, Yesterday, This Week, This Month, Older,
/// Unknown Date - alphabetical order would scramble that (e.g. "Older"
/// sorts before "This Week").
fn date_bucket_rank(label: &str) -> u8 {
    match label {
        "Today" => 0,
        "Yesterday" => 1,
        "This Week" => 2,
        "This Month" => 3,
        "Older" => 4,
        _ => 5, // "Unknown Date" (date_bucket_label's own defensive fallback)
    }
}

/// Primary sort for "group by date": date bucket first (so same-bucket rows
/// land in contiguous runs - required for `group_section_sorter` below to
/// find clean section boundaries), then the same dirs-first/natural-name
/// order `default_sorter` uses within a bucket. Installed on `sort_model`
/// directly by `AppState::apply_group_for_current_dir` while grouped,
/// bypassing the live `column_view.sorter()` link (column-click sorting is
/// disabled for the duration - see that function's doc comment).
pub(crate) fn group_sorter() -> gtk::CustomSorter {
    gtk::CustomSorter::new(|a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        let now = std::time::SystemTime::now();
        let rank_a = date_bucket_rank(crate::core::fs_model::date_bucket_label(
            entry_a.modified,
            now,
        ));
        let rank_b = date_bucket_rank(crate::core::fs_model::date_bucket_label(
            entry_b.modified,
            now,
        ));
        let ordering =
            rank_a
                .cmp(&rank_b)
                .then_with(|| match entry_b.is_dir.cmp(&entry_a.is_dir) {
                    std::cmp::Ordering::Equal => {
                        natord::compare_ignore_case(&entry_a.name, &entry_b.name)
                    }
                    other => other,
                });
        to_gtk_ordering(ordering)
    })
}

/// Section boundary detector paired with `group_sorter` via `gtk::
/// SortListModel::set_section_sorter` - compares *only* the date bucket, so
/// `GtkSectionModel` (which `SortListModel` implements once a section
/// sorter is set) reports a new section exactly where the bucket changes.
/// GTK renders one header (via `group_header_factory`) per section this
/// finds - no synthetic rows involved, unlike the old `is_group_header`
/// approach this replaced.
pub(crate) fn group_section_sorter() -> gtk::CustomSorter {
    gtk::CustomSorter::new(|a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        let now = std::time::SystemTime::now();
        let rank_a = date_bucket_rank(crate::core::fs_model::date_bucket_label(
            entry_a.modified,
            now,
        ));
        let rank_b = date_bucket_rank(crate::core::fs_model::date_bucket_label(
            entry_b.modified,
            now,
        ));
        to_gtk_ordering(rank_a.cmp(&rank_b))
    })
}

/// Renders the "Today"/"Yesterday"/... section headers `ColumnView.header-
/// factory` calls once per section boundary `group_section_sorter` finds -
/// a real `GtkListHeader`, not a row in `store`. Installed on `column_view`
/// only while grouped (`AppState::apply_group_for_current_dir` clears it
/// back to `None` for `GroupBy::None`, since a `Some` header factory over a
/// model with no section sorter would still render exactly one header, at
/// the very top, covering the whole list).
pub(crate) fn group_header_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let header = item.downcast_ref::<gtk::ListHeader>().unwrap();
        let label = gtk::Label::builder()
            .halign(gtk::Align::Start)
            .margin_top(6)
            .margin_bottom(2)
            .margin_start(6)
            .build();
        label.add_css_class("heading");
        header.set_child(Some(&label));
    });
    factory.connect_bind(|_, item| {
        let header = item.downcast_ref::<gtk::ListHeader>().unwrap();
        let label = header.child().and_downcast::<gtk::Label>().unwrap();
        let Some(boxed) = header.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let entry = boxed.borrow::<FileEntry>();
        let bucket =
            crate::core::fs_model::date_bucket_label(entry.modified, std::time::SystemTime::now());
        label.set_label(bucket);
    });
    factory
}

/// Appends a plugin-registered custom column (Phase 5) to an already-built
/// `column_view`. Reuses the same `setup_label`/`bound_item_label`/
/// `apply_row_density` machinery the three built-in text columns
/// (size/modified) use, so plugin columns get identical density/margin
/// behavior for free.
///
/// Deliberately does **not** call `.set_id(...)` or `.set_sorter(...)` on the
/// resulting `gtk::ColumnViewColumn` - v1 scope (see the plan): plugin
/// columns are purely display columns, never wired into
/// `default_sorter`/`size_sorter`/`modified_sorter`,
/// `AppState::handle_sort_change`, or `apply_group_for_current_dir`, all of
/// which only ever look at the three built-in columns by their fixed
/// "name"/"size"/"modified" ids.
pub(crate) fn append_plugin_column(
    column_view: &gtk::ColumnView,
    registry: Rc<crate::plugins::PluginRegistry>,
    column_id: String,
    title: &str,
    config: Rc<ConfigStore>,
) {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| setup_label(item, gtk::Align::Start));
    factory.connect_bind(move |_, item| {
        let (boxed, label) = bound_item_label(item);
        apply_row_density(&label, config.snapshot().settings.compact_view);

        // Copy what's needed out of the `Ref<FileEntry>` and let it go out
        // of scope *before* calling `registry.column_value` below: that call
        // may run arbitrary plugin (Lua) code, which could itself re-enter
        // GTK/AppState (e.g. via a hook it schedules), and a `BoxedAnyObject`
        // borrow still outstanding at that point risks the same double-borrow
        // panic class this codebase's history has already hit and fixed
        // elsewhere (see `PluginRegistry::dispatch_menu_action`'s doc
        // comment).
        let path = boxed.borrow::<FileEntry>().path.clone();

        let value = registry.column_value(&column_id, &path);
        label.set_label(&value);
    });

    let column = gtk::ColumnViewColumn::builder()
        .title(title)
        .factory(&factory)
        .build();
    column_view.append_column(&column);
}

// Single call site (`ui::window.rs`), destructured there with named
// bindings — a type alias for this 12-element tuple would relocate the
// complexity without adding clarity.
#[allow(clippy::type_complexity)]
pub fn build_file_view(
    config: Rc<ConfigStore>,
) -> (
    gtk::Widget,
    gio::ListStore,
    gtk::MultiSelection,
    gtk::ColumnView,
    gtk::ColumnViewColumn,
    gtk::ColumnViewColumn,
    gtk::ColumnViewColumn,
    StateCell,
    gtk::GridView,
    gtk::Stack,
    Vec<(&'static str, gtk::ColumnViewColumn)>,
    gtk::SortListModel,
) {
    let state_cell: StateCell = Rc::new(RefCell::new(None));

    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let sort_model = gtk::SortListModel::new(Some(store.clone()), None::<gtk::Sorter>);
    let selection_model = gtk::MultiSelection::new(Some(sort_model.clone()));

    let column_view = gtk::ColumnView::builder().model(&selection_model).build();

    let name_column = gtk::ColumnViewColumn::builder()
        .title("Name")
        .factory(&name_factory(config.clone(), state_cell.clone()))
        .expand(true)
        .build();
    name_column.set_id(Some("name"));
    name_column.set_sorter(Some(&default_sorter()));

    let size_column = gtk::ColumnViewColumn::builder()
        .title("Size")
        .factory(&size_factory(config.clone()))
        .build();
    size_column.set_id(Some("size"));
    size_column.set_sorter(Some(&size_sorter()));

    let modified_column = gtk::ColumnViewColumn::builder()
        .title("Modified")
        .factory(&modified_factory(config.clone()))
        .build();
    modified_column.set_id(Some("modified"));
    modified_column.set_sorter(Some(&modified_sorter()));

    column_view.append_column(&name_column);
    column_view.append_column(&size_column);
    column_view.append_column(&modified_column);

    // Optional Type/Permissions/Owner/Group columns (View > Columns), hidden
    // unless the id is in `Settings.visible_columns` - global, not
    // per-folder, matching `compact_view`. Deliberately no `.set_sorter(...)`
    // (v1 scope, same as the plugin columns above): only the three built-in
    // columns are wired into `default_sorter`/`size_sorter`/`modified_sorter`
    // and `AppState::handle_sort_change`.
    let visible_columns = config.snapshot().settings.visible_columns.clone();
    let optional_column_specs: [(&'static str, &str, gtk::SignalListItemFactory); 4] = [
        ("type", "Type", type_factory(config.clone())),
        (
            "permissions",
            "Permissions",
            permissions_factory(config.clone()),
        ),
        ("owner", "Owner", owner_factory(config.clone())),
        ("group", "Group", group_factory(config.clone())),
    ];
    let mut optional_columns = Vec::new();
    for (id, title, factory) in optional_column_specs {
        let column = gtk::ColumnViewColumn::builder()
            .title(title)
            .factory(&factory)
            .visible(visible_columns.iter().any(|v| v == id))
            .build();
        column.set_id(Some(id));
        column_view.append_column(&column);
        optional_columns.push((id, column));
    }

    // Native drag-to-reorder column headers - no custom code needed beyond
    // this one property.
    column_view.set_reorderable(true);

    sort_model.set_sorter(column_view.sorter().as_ref());

    // ColumnView/ListView only virtualize (realize widgets for visible rows
    // only) when scrolled inside a viewport - without this wrapper it would
    // just allocate every row's widgets up front.
    let scrolled_window = gtk::ScrolledWindow::builder()
        .child(&column_view)
        .vexpand(true)
        .hexpand(true)
        .build();

    // Background drop target: catches drops on empty space below/around
    // the rows (and anywhere a per-row target's own drop handler declined
    // to run) and always moves into the current directory - the same
    // fallback per-row drop targets use for non-folder rows.
    let background_drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::all(),
    );
    let state_cell_for_background = state_cell.clone();
    background_drop_target.connect_drop(move |_, value, _, _| {
        let Some(state) = state_cell_for_background.borrow().clone() else {
            return false;
        };
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let sources: Vec<PathBuf> = file_list.files().iter().filter_map(|f| f.path()).collect();
        if sources.is_empty() {
            return false;
        }
        let dest_dir = state.current_dir();
        state.move_paths_into(sources, dest_dir);
        true
    });
    scrolled_window.add_controller(background_drop_target);

    // Grid/icon view: an alternative presentation of the exact same
    // `store`/`selection_model` (GtkGridView and GtkColumnView can both
    // drive one shared `GtkSelectionModel` at once), toggled via
    // `win.view-mode` in `window.rs`'s View menu - switching views
    // preserves the current selection since it's the same model.
    let grid_view = gtk::GridView::builder()
        .model(&selection_model)
        .factory(&grid_factory(state_cell.clone()))
        .build();
    let grid_scrolled = gtk::ScrolledWindow::builder()
        .child(&grid_view)
        .vexpand(true)
        .hexpand(true)
        .build();

    let grid_background_drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::all(),
    );
    let state_cell_for_grid_background = state_cell.clone();
    grid_background_drop_target.connect_drop(move |_, value, _, _| {
        let Some(state) = state_cell_for_grid_background.borrow().clone() else {
            return false;
        };
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let sources: Vec<PathBuf> = file_list.files().iter().filter_map(|f| f.path()).collect();
        if sources.is_empty() {
            return false;
        }
        let dest_dir = state.current_dir();
        state.move_paths_into(sources, dest_dir);
        true
    });
    grid_scrolled.add_controller(grid_background_drop_target);

    let view_stack = gtk::Stack::new();
    view_stack.add_named(&scrolled_window, Some("list"));
    view_stack.add_named(&grid_scrolled, Some("grid"));
    view_stack.set_visible_child_name("list");

    (
        view_stack.clone().upcast::<gtk::Widget>(),
        store,
        selection_model,
        column_view,
        name_column,
        size_column,
        modified_column,
        state_cell,
        grid_view,
        view_stack,
        optional_columns,
        sort_model,
    )
}
