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

// Files above this size don't get a thumbnail at all - they just show the
// content-type icon. Decoding is off the main thread now (see
// `request_thumbnail`), so this bounds I/O and memory rather than UI
// latency.
const THUMBNAIL_MAX_BYTES: u64 = 20 * 1024 * 1024;
const THUMBNAIL_PX: i32 = 48;
// Grid view cells are much bigger than a list row, so their thumbnails
// decode at a larger size - a separate `RowCache` instance per view (see
// `grid_factory`) avoids the two sizes fighting over the same cache entries.
const GRID_THUMBNAIL_PX: i32 = 96;

/// Upper bound on entries kept in one `RowCache` map. On overflow the map is
/// cleared outright rather than evicted entry-by-entry: the working set is
/// whatever folder is on screen, so "start fresh" costs one folder's worth of
/// re-derivation and needs no LRU bookkeeping in the bind path. Without any
/// bound at all these maps grew for the whole session - every file browsed
/// kept a decoded texture alive.
const ROW_CACHE_MAX_ENTRIES: usize = 4096;

/// Per-file-view cache for the two expensive things a row bind needs:
/// the file's content type and its thumbnail. One is created per factory and
/// shared by every bind for that view's lifetime.
///
/// Both are keyed by path with `(size, modified)` stored alongside, so a file
/// that changes on disk is re-derived instead of showing stale data forever.
/// Negative results are cached too: a file that failed to decode (corrupt,
/// unsupported subformat) must not be retried on every single scroll past it.
///
/// The content-type half is the load-bearing addition. `bind` calls
/// `infer::get_from_path`, which **opens and reads the file**, whenever
/// `content_type_guess` is uncertain - i.e. for every extensionless file -
/// and that ran uncached, on the GTK main thread, on every bind and every
/// recycle while scrolling.
#[derive(Default)]
struct RowCache {
    content_types: HashMap<PathBuf, (u64, Option<SystemTime>, String)>,
    thumbnails: HashMap<PathBuf, (u64, Option<SystemTime>, Option<gtk::gdk::Texture>)>,
    /// Paths with a decode already in flight, so scrolling a row off and
    /// back on screen doesn't queue a second decode of the same file.
    pending: std::collections::HashSet<PathBuf>,
}

type SharedRowCache = Rc<RefCell<RowCache>>;

fn is_fresh(cached_size: u64, cached_modified: Option<SystemTime>, entry: &FileEntry) -> bool {
    cached_size == entry.size && cached_modified == entry.modified
}

impl RowCache {
    fn content_type(&self, entry: &FileEntry) -> Option<String> {
        self.content_types
            .get(&entry.path)
            .filter(|(size, modified, _)| is_fresh(*size, *modified, entry))
            .map(|(_, _, content_type)| content_type.clone())
    }

    fn put_content_type(&mut self, entry: &FileEntry, content_type: String) {
        if self.content_types.len() >= ROW_CACHE_MAX_ENTRIES {
            self.content_types.clear();
        }
        self.content_types.insert(
            entry.path.clone(),
            (entry.size, entry.modified, content_type),
        );
    }

    /// `Some(None)` means "known to have no thumbnail" - distinct from
    /// `None`, which means "not looked at yet".
    fn thumbnail(&self, entry: &FileEntry) -> Option<Option<gtk::gdk::Texture>> {
        self.thumbnails
            .get(&entry.path)
            .filter(|(size, modified, _)| is_fresh(*size, *modified, entry))
            .map(|(_, _, texture)| texture.clone())
    }

    /// Claims `path` for decoding. Returns false if a decode is already in
    /// flight for it.
    fn begin_decode(&mut self, path: &std::path::Path) -> bool {
        self.pending.insert(path.to_path_buf())
    }

    fn finish_decode(
        &mut self,
        entry_path: &std::path::Path,
        size: u64,
        modified: Option<SystemTime>,
        texture: Option<gtk::gdk::Texture>,
    ) {
        self.pending.remove(entry_path);
        if self.thumbnails.len() >= ROW_CACHE_MAX_ENTRIES {
            self.thumbnails.clear();
        }
        self.thumbnails
            .insert(entry_path.to_path_buf(), (size, modified, texture));
    }
}

/// The file's content type, sniffing the file's magic bytes only when the
/// name-based guess is uncertain *and* the answer isn't already cached.
fn content_type_for(cache: &SharedRowCache, entry: &FileEntry) -> String {
    if let Some(content_type) = cache.borrow().content_type(entry) {
        return content_type;
    }

    let (mut content_type, uncertain) = gio::content_type_guess(Some(&entry.name), None::<&[u8]>);
    if uncertain
        && entry.size > 0
        && let Ok(Some(kind)) = infer::get_from_path(&entry.path)
        && let Some(sniffed) = gio::content_type_from_mime_type(kind.mime_type())
    {
        content_type = sniffed;
    }

    let content_type = content_type.to_string();
    cache
        .borrow_mut()
        .put_content_type(entry, content_type.clone());
    content_type
}

/// Points `image` at the best available representation of `entry`: a cached
/// thumbnail if there is one, otherwise the content-type icon immediately
/// plus a background decode that swaps the texture in when it lands.
///
/// The decode used to be synchronous, at bind time, on the GTK main thread -
/// up to `THUMBNAIL_MAX_BYTES` of JPEG per row, which is what made scrolling
/// a folder of photos stutter.
fn apply_row_image(
    cache: &SharedRowCache,
    list_item: &gtk::ListItem,
    image: &gtk::Image,
    entry: &FileEntry,
    content_type: &str,
    size_px: i32,
    symbolic: bool,
) {
    let is_image = gio::content_type_get_mime_type(content_type)
        .is_some_and(|mime| mime.starts_with("image/"));

    let cached = if is_image {
        cache.borrow().thumbnail(entry)
    } else {
        None
    };
    if let Some(Some(texture)) = cached {
        image.set_paintable(Some(&texture));
        return;
    }

    let icon = if symbolic {
        gio::content_type_get_symbolic_icon(content_type)
    } else {
        gio::content_type_get_icon(content_type)
    };
    image.set_from_gicon(&icon);

    // `cached == Some(None)` means a previous decode already established
    // there's no thumbnail to be had - don't try again.
    if is_image && cached.is_none() && entry.size > 0 && entry.size <= THUMBNAIL_MAX_BYTES {
        request_thumbnail(cache, list_item, image, entry, size_px);
    }
}

/// Decodes `entry`'s thumbnail off the GTK main thread and applies it when
/// it arrives.
///
/// Uses gdk-pixbuf's own async loader rather than this app's usual
/// `RUNTIME.spawn` + `async_channel` bridge: `Pixbuf` is a GObject and isn't
/// `Send`, so it can't be handed back from a tokio task. The GIO async API
/// does the decode on a worker thread and invokes the callback on the main
/// context, which gets the same result without moving a non-`Send` type
/// across threads.
// `gtk::gdk::Texture::for_pixbuf` is deprecated since GTK 4.20 with no
// behavior-identical replacement available in this binding version;
// migrating would require re-encoding through bytes and is out of scope.
#[allow(deprecated)]
fn request_thumbnail(
    cache: &SharedRowCache,
    list_item: &gtk::ListItem,
    image: &gtk::Image,
    entry: &FileEntry,
    size_px: i32,
) {
    let path = entry.path.clone();
    if !cache.borrow_mut().begin_decode(&path) {
        return;
    }

    let size = entry.size;
    let modified = entry.modified;
    let file = gio::File::for_path(&path);
    let cache = cache.clone();
    let list_item = list_item.clone();
    let image = image.clone();

    file.read_async(
        glib::Priority::DEFAULT,
        gio::Cancellable::NONE,
        move |stream| {
            let stream = match stream {
                Ok(stream) => stream,
                Err(_) => {
                    cache
                        .borrow_mut()
                        .finish_decode(&path, size, modified, None);
                    return;
                }
            };
            gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale_async(
                &stream,
                size_px,
                size_px,
                true,
                gio::Cancellable::NONE,
                move |pixbuf| {
                    let texture = pixbuf
                        .ok()
                        .map(|pixbuf| gtk::gdk::Texture::for_pixbuf(&pixbuf));
                    cache
                        .borrow_mut()
                        .finish_decode(&path, size, modified, texture.clone());
                    // GTK recycles list items aggressively while scrolling,
                    // so by the time a decode lands this widget may well be
                    // showing a completely different file. Applying the
                    // texture anyway would paint one file's thumbnail onto
                    // another file's row.
                    if let Some(texture) = texture
                        && row_still_shows(&list_item, &path)
                    {
                        image.set_paintable(Some(&texture));
                    }
                },
            );
        },
    );
}

/// True if `list_item` is still bound to the file at `path`.
fn row_still_shows(list_item: &gtk::ListItem, path: &std::path::Path) -> bool {
    list_item
        .item()
        .and_downcast::<glib::BoxedAnyObject>()
        .is_some_and(|boxed| boxed.borrow::<FileEntry>().path == path)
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
    drag_source.set_actions(gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
    // Weak, not a strong clone. `list_item` owns `container`, `container`
    // owns this controller, and the controller owns this closure - so a
    // strong capture closes a GObject reference cycle, and GObject has no
    // cycle collector. Every `ListItem` ever built then leaked its whole
    // widget subtree (Box + Image + Labels + both controllers, ~11 KB
    // measured), which is why RSS climbed steadily the longer the app was
    // used to browse folders.
    let list_item_for_drag = list_item.downgrade();
    drag_source.connect_prepare(move |_, _, _| {
        let boxed = list_item_for_drag
            .upgrade()?
            .item()
            .and_downcast::<glib::BoxedAnyObject>()?;
        let entry = boxed.borrow::<FileEntry>();
        let file = gio::File::for_path(&entry.path);
        let file_list = gtk::gdk::FileList::from_array(&[file]);
        Some(gtk::gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    container.add_controller(drag_source);

    // Middle-click on a folder opens it in a new tab. Weak list item for the
    // same cycle reason as the drag source above; reads the row's *current*
    // entry at click time since rows are recycled.
    let list_item_for_middle = list_item.downgrade();
    let middle_click = gtk::GestureClick::new();
    middle_click.set_button(2);
    middle_click.connect_pressed(move |gesture, _, _, _| {
        let Some(boxed) = list_item_for_middle
            .upgrade()
            .and_then(|li| li.item())
            .and_downcast::<glib::BoxedAnyObject>()
        else {
            return;
        };
        let entry = boxed.borrow::<FileEntry>();
        if entry.is_dir
            && let Some(widget) = gesture.widget()
        {
            let _ = widget.activate_action("app.open-tab-at", Some(&entry.path.to_variant()));
        }
    });
    container.add_controller(middle_click);
    let state_cell_for_context = state_cell.clone();

    // Context-click on a row that is not selected makes it the selection
    // (a selected row keeps the whole selection). Runs in the bubble phase
    // before the view-level gesture pops the menu up. Weak list item: see
    // the drag source above.
    let list_item_for_context = list_item.downgrade();
    let context_click = gtk::GestureClick::new();
    context_click.set_button(3);
    context_click.connect_pressed(move |_, _, _, _| {
        let Some(list_item) = list_item_for_context.upgrade() else {
            return;
        };
        let Some(state) = state_cell_for_context.borrow().clone() else {
            return;
        };
        state.select_for_context_menu(list_item.position());
    });
    container.add_controller(context_click);

    // Drop-to-move support: dropping files onto a folder row moves them
    // into that folder; dropping onto a non-folder row falls back to the
    // current directory, same as the general-background drop target
    // attached to the `ScrolledWindow` in `build_file_view`. Accepts every
    // `DragAction` the source offers (not just MOVE) - some apps only ever
    // declare COPY for their own dragged files, and this app always
    // performs a real filesystem move regardless of what the source
    // declared, so refusing non-MOVE-declaring sources would just reject
    // otherwise-perfectly-good drops for no benefit.
    let drop_target = crate::ui::dnd::new_file_drop_target();
    // Weak for the same cycle reason as `list_item_for_drag` above.
    let list_item_for_drop = list_item.downgrade();
    drop_target.connect_drop(move |t, value, _, _| {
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
            .upgrade()
            .and_then(|list_item| list_item.item())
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
        crate::ui::dnd::transfer(&state, sources, dest_dir, crate::ui::dnd::copy_requested(t));
        true
    });
    // Only folder rows are real destinations worth outlining.
    let list_item_for_hover = list_item.downgrade();
    crate::ui::dnd::highlight_on_hover(&drop_target, move || {
        list_item_for_hover
            .upgrade()
            .and_then(|li| li.item())
            .and_downcast::<glib::BoxedAnyObject>()
            .is_some_and(|boxed| boxed.borrow::<FileEntry>().is_dir)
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

/// Icon size in px for a zoom step, relative to a base size. Grid view uses
/// 25% of the base per step; list view (see `list_icon_px`) only a few px.
fn grid_icon_px(zoom: i32) -> i32 {
    (GRID_THUMBNAIL_PX * (4 + zoom) / 4).max(32)
}

/// List-view icon size: modest steps around the normal/compact baseline.
/// `-1` (themed default) is kept when nothing needs overriding, so zoom 0
/// renders exactly as before.
fn list_icon_px(zoom: i32, compact: bool) -> i32 {
    if zoom == 0 {
        return if compact { 14 } else { -1 };
    }
    let base = if compact { 14 } else { 16 };
    (base + 3 * zoom).max(10)
}

fn config_snapshot_zoom(config: &ConfigStore) -> i32 {
    config.snapshot().settings.zoom_level
}

fn name_factory(config: Rc<ConfigStore>, state_cell: StateCell) -> gtk::SignalListItemFactory {
    let row_cache: SharedRowCache = Rc::new(RefCell::new(RowCache::default()));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| setup_name_item(item, state_cell.clone()));
    factory.connect_bind(move |_, item| {
        let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let (boxed, image, label, color_dot) = bound_name_item(item);
        let entry = boxed.borrow::<FileEntry>();
        let compact = config.snapshot().settings.compact_view;
        image.set_pixel_size(list_icon_px(config_snapshot_zoom(&config), compact));
        apply_row_density(&label, compact);

        // Category rules (Phase 4): first enabled rule matching this entry,
        // by priority order. A matched rule's icon (if any) overrides the
        // is_dir/content-type icon; its color (if any) renders as a small
        // "\u{25CF}" dot after the name.
        //
        // Classified *before* the icon is chosen, not after: thumbnails are
        // applied asynchronously now, so a rule icon set first and a
        // thumbnail arriving later would let the thumbnail win. Deciding up
        // front means a rule icon simply skips the thumbnail path.
        let config_snapshot = config.snapshot();
        let rule = crate::core::categorize::classify(&entry, &config_snapshot.category_rules);
        let rule_icon = rule.and_then(|r| r.icon_name.as_deref());

        if let Some(icon_name) = rule_icon {
            image.set_icon_name(Some(icon_name));
        } else if entry.is_dir {
            image.set_icon_name(Some("folder-symbolic"));
        } else {
            let content_type = content_type_for(&row_cache, &entry);
            apply_row_image(
                &row_cache,
                list_item,
                &image,
                &entry,
                &content_type,
                THUMBNAIL_PX,
                true,
            );
        }
        image.set_icon_size(gtk::IconSize::Normal);
        let name = if entry.is_dir {
            format!("{}/", entry.name)
        } else {
            entry.name.clone()
        };
        label.set_label(&name);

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
    drag_source.set_actions(gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
    // Weak, not a strong clone. `list_item` owns `container`, `container`
    // owns this controller, and the controller owns this closure - so a
    // strong capture closes a GObject reference cycle, and GObject has no
    // cycle collector. Every `ListItem` ever built then leaked its whole
    // widget subtree (Box + Image + Labels + both controllers, ~11 KB
    // measured), which is why RSS climbed steadily the longer the app was
    // used to browse folders.
    let list_item_for_drag = list_item.downgrade();
    drag_source.connect_prepare(move |_, _, _| {
        let boxed = list_item_for_drag
            .upgrade()?
            .item()
            .and_downcast::<glib::BoxedAnyObject>()?;
        let entry = boxed.borrow::<FileEntry>();
        let file = gio::File::for_path(&entry.path);
        let file_list = gtk::gdk::FileList::from_array(&[file]);
        Some(gtk::gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    container.add_controller(drag_source);

    // Middle-click on a folder opens it in a new tab. Weak list item for the
    // same cycle reason as the drag source above; reads the row's *current*
    // entry at click time since rows are recycled.
    let list_item_for_middle = list_item.downgrade();
    let middle_click = gtk::GestureClick::new();
    middle_click.set_button(2);
    middle_click.connect_pressed(move |gesture, _, _, _| {
        let Some(boxed) = list_item_for_middle
            .upgrade()
            .and_then(|li| li.item())
            .and_downcast::<glib::BoxedAnyObject>()
        else {
            return;
        };
        let entry = boxed.borrow::<FileEntry>();
        if entry.is_dir
            && let Some(widget) = gesture.widget()
        {
            let _ = widget.activate_action("app.open-tab-at", Some(&entry.path.to_variant()));
        }
    });
    container.add_controller(middle_click);
    let state_cell_for_context = state_cell.clone();

    // Context-click on a row that is not selected makes it the selection
    // (a selected row keeps the whole selection). Runs in the bubble phase
    // before the view-level gesture pops the menu up. Weak list item: see
    // the drag source above.
    let list_item_for_context = list_item.downgrade();
    let context_click = gtk::GestureClick::new();
    context_click.set_button(3);
    context_click.connect_pressed(move |_, _, _, _| {
        let Some(list_item) = list_item_for_context.upgrade() else {
            return;
        };
        let Some(state) = state_cell_for_context.borrow().clone() else {
            return;
        };
        state.select_for_context_menu(list_item.position());
    });
    container.add_controller(context_click);

    let drop_target = crate::ui::dnd::new_file_drop_target();
    // Weak for the same cycle reason as `list_item_for_drag` above.
    let list_item_for_drop = list_item.downgrade();
    drop_target.connect_drop(move |t, value, _, _| {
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
            .upgrade()
            .and_then(|list_item| list_item.item())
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
        crate::ui::dnd::transfer(&state, sources, dest_dir, crate::ui::dnd::copy_requested(t));
        true
    });
    // Only folder rows are real destinations worth outlining.
    let list_item_for_hover = list_item.downgrade();
    crate::ui::dnd::highlight_on_hover(&drop_target, move || {
        list_item_for_hover
            .upgrade()
            .and_then(|li| li.item())
            .and_downcast::<glib::BoxedAnyObject>()
            .is_some_and(|boxed| boxed.borrow::<FileEntry>().is_dir)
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
fn grid_factory(config: Rc<ConfigStore>, state_cell: StateCell) -> gtk::SignalListItemFactory {
    let row_cache: SharedRowCache = Rc::new(RefCell::new(RowCache::default()));
    // Thumbnails are decoded at the zoomed size, so a zoom change must drop
    // the cached textures or old-size ones would be shown stretched/shrunk.
    let last_zoom = std::cell::Cell::new(config_snapshot_zoom(&config));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| setup_grid_item(item, state_cell.clone()));
    factory.connect_bind(move |_, item| {
        let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let (boxed, image, label) = bound_grid_item(item);
        let entry = boxed.borrow::<FileEntry>();
        let zoom = config_snapshot_zoom(&config);
        if last_zoom.replace(zoom) != zoom {
            row_cache.borrow_mut().thumbnails.clear();
        }
        let icon_px = grid_icon_px(zoom);
        image.set_pixel_size(icon_px);

        if entry.is_dir {
            image.set_icon_name(Some("folder"));
        } else {
            let content_type = content_type_for(&row_cache, &entry);
            apply_row_image(
                &row_cache,
                list_item,
                &image,
                &entry,
                &content_type,
                icon_px,
                false,
            );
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
//
// `folders_first` is captured at construction; `AppState::set_folders_first`
// rebuilds the sorters when the setting flips.
pub(crate) fn default_sorter(folders_first: bool) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        to_gtk_ordering(crate::core::fs_model::compare_by_name(
            &entry_a,
            &entry_b,
            folders_first,
        ))
    })
}

/// Sorter for the optional Type column: lowercase extension, then natural
/// name order (see `fs_model::compare_by_type`).
pub(crate) fn type_sorter(folders_first: bool) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| {
        let boxed_a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let boxed_b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let entry_a = boxed_a.borrow::<FileEntry>();
        let entry_b = boxed_b.borrow::<FileEntry>();
        to_gtk_ordering(crate::core::fs_model::compare_by_type(
            &entry_a,
            &entry_b,
            folders_first,
        ))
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
pub(crate) fn group_sorter(folders_first: bool) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| {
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
        let ordering = rank_a.cmp(&rank_b).then_with(|| {
            crate::core::fs_model::compare_by_name(&entry_a, &entry_b, folders_first)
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
/// What a pointer position inside a list/grid view lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewHit {
    /// A file/folder row (`row` in a ColumnView, `child` in a GridView).
    Item,
    /// Column header or other chrome: not empty space, not an item.
    Chrome,
    /// Empty space.
    Empty,
}

/// Classifies the widget at `(x, y)` (view coordinates) by walking from the
/// picked widget up to `view`. GTK4 css names: ColumnView rows are `row`,
/// GridView children are `child`, the column header row is `header`
/// (column titles are `button`s).
pub fn hit_test(view: &impl IsA<gtk::Widget>, x: f64, y: f64) -> ViewHit {
    let view = view.upcast_ref::<gtk::Widget>();
    let mut node = view.pick(x, y, gtk::PickFlags::DEFAULT);
    while let Some(widget) = node {
        if &widget == view {
            break;
        }
        let name = widget.css_name();
        if name == "header" || name == "button" || widget.has_css_class("header") {
            return ViewHit::Chrome;
        }
        if name == "row" || name == "child" {
            return ViewHit::Item;
        }
        node = widget.parent();
    }
    ViewHit::Empty
}

/// Wires empty-space clicks on `view`: a plain left click selects the
/// current folder, a right click does the same and pops `popover` up; a
/// right click on an item just pops the menu up (the row's own gesture has
/// already fixed up the selection). The left click acts on release, so a
/// rubber-band drag (which claims the sequence) is never disturbed.
pub fn attach_view_click_handling(
    view: &impl IsA<gtk::Widget>,
    state_cell: StateCell,
    popover: &gtk::PopoverMenu,
) {
    let left = gtk::GestureClick::new();
    left.set_button(1);
    left.set_propagation_phase(gtk::PropagationPhase::Bubble);
    let view_left = view.clone().upcast::<gtk::Widget>();
    let state_left = state_cell.clone();
    left.connect_released(move |gesture, n_press, x, y| {
        let mods = gesture.current_event_state();
        if n_press != 1
            || mods.intersects(
                gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::SHIFT_MASK,
            )
            || hit_test(&view_left, x, y) != ViewHit::Empty
        {
            return;
        }
        if let Some(state) = state_left.borrow().clone() {
            state.select_current_dir();
        }
    });
    view.add_controller(left);

    let right = gtk::GestureClick::new();
    right.set_button(3);
    right.set_propagation_phase(gtk::PropagationPhase::Bubble);
    let view_right = view.clone().upcast::<gtk::Widget>();
    let popover = popover.clone();
    right.connect_pressed(move |_, _, x, y| {
        match hit_test(&view_right, x, y) {
            ViewHit::Chrome => return,
            ViewHit::Empty => {
                if let Some(state) = state_cell.borrow().clone() {
                    state.select_current_dir();
                }
            }
            ViewHit::Item => {
                // Rows the cell gesture could not map (other columns) keep
                // the current selection; it is never the bare folder.
                if let Some(state) = state_cell.borrow().clone() {
                    state.set_dir_selected(false);
                }
            }
        }
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
    });
    view.add_controller(right);
}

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
    name_column.set_sorter(Some(&default_sorter(
        config.snapshot().settings.folders_first,
    )));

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
    // per-folder, matching `compact_view`. Only "type" gets a sorter (it
    // backs `SortColumn::Type`); Permissions/Owner/Group stay display-only.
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
        if id == "type" {
            column.set_sorter(Some(&type_sorter(config.snapshot().settings.folders_first)));
        }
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
    let background_drop_target = crate::ui::dnd::new_file_drop_target();
    let state_cell_for_background = state_cell.clone();
    background_drop_target.connect_drop(move |t, value, _, _| {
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
        crate::ui::dnd::transfer(&state, sources, dest_dir, crate::ui::dnd::copy_requested(t));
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
        .factory(&grid_factory(config.clone(), state_cell.clone()))
        .build();
    let grid_scrolled = gtk::ScrolledWindow::builder()
        .child(&grid_view)
        .vexpand(true)
        .hexpand(true)
        .build();

    let grid_background_drop_target = crate::ui::dnd::new_file_drop_target();
    let state_cell_for_grid_background = state_cell.clone();
    grid_background_drop_target.connect_drop(move |t, value, _, _| {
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
        crate::ui::dnd::transfer(&state, sources, dest_dir, crate::ui::dnd::copy_requested(t));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Guards the reference-cycle fix in `setup_name_item`/`setup_grid_item`.
    ///
    /// Those build `ListItem -> container -> controller -> closure`, and the
    /// closure needs the `ListItem` back at signal time to read whichever row
    /// is currently bound. Capturing it strongly closes a cycle, and GObject
    /// has no cycle collector, so every list row ever built leaks its whole
    /// widget subtree. Measured before the fix: ~11 KB per row created, which
    /// on a 300-file folder meant ~3.5 MB leaked per refresh and RSS climbing
    /// without bound for as long as the app was used to browse.
    ///
    /// `gtk::ListItem` has no public constructor (only list widgets make
    /// them), so this reproduces the same ownership shape with plain widgets:
    /// parent owns child, child owns the controller, the controller's closure
    /// refers back to the parent.
    ///
    /// Routed through `run_on_gtk_test_thread` and self-skipping without a
    /// display, per this crate's convention for GTK-touching tests.
    #[test]
    fn a_controller_closure_referring_back_to_its_ancestor_must_not_keep_it_alive() {
        let ran = crate::plugins::registry::run_on_gtk_test_thread(|| {
            let parent = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let child = gtk::Box::new(gtk::Orientation::Vertical, 0);
            parent.append(&child);

            let parent_weak_in_closure = parent.downgrade();
            let drag_source = gtk::DragSource::new();
            drag_source.set_actions(gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
            drag_source.connect_prepare(move |_, _, _| {
                // Exactly the shape the real factories use: reach back up for
                // the bound row, weakly.
                let _ = parent_weak_in_closure.upgrade();
                None
            });
            child.add_controller(drag_source);

            let observer = parent.downgrade();
            drop(child);
            drop(parent);

            assert!(
                observer.upgrade().is_none(),
                "the widget subtree must be freed once the last external \
                 reference drops - if this fails, a controller closure is \
                 holding a strong reference back up the tree and every row \
                 the file view builds is leaking"
            );
        });
        if ran.is_none() {
            eprintln!("skipping: no display available to initialize GTK");
        }
    }
}
