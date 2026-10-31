//! Disk usage analyzer: a Filelight-style radial map of what is taking up
//! space, backed by `core::disk_usage`'s parallel scanner. Opened from the
//! main menu / `win.disk-usage`.

use std::cell::RefCell;
use std::f64::consts::PI;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::app_state::AppState;
use crate::core::disk_usage::{ScanOptions, ScanProgress, SizeMode, UsageTree, format_bytes};

/// How many rings out from the centre are drawn. Filelight shows a similar
/// depth; past this the arcs are too thin to hit with a pointer and the
/// colours stop being distinguishable, so more rings cost render time
/// without telling the user anything.
const RINGS: usize = 5;

/// Segments thinner than this are skipped entirely. On a real home directory
/// a single ring can contain tens of thousands of children, almost all of
/// them sub-pixel; drawing them is pure cost, and they'd be unclickable
/// anyway. The space they'd occupy is simply left as background, which reads
/// correctly as "lots of small things".
const MIN_SEGMENT_RADIANS: f64 = 0.006;

/// How many entries the "largest items" side list shows.
const TOP_LIST_LEN: usize = 20;

const CENTRE_RADIUS_FRACTION: f64 = 0.18;

/// Rebuilds the chart and the side list after the focused folder changes.
/// A type alias per this project's convention for `clippy::type_complexity`.
type Refresh = Rc<dyn Fn()>;

/// Late-bound handle to `Refresh`, so the widgets it creates can call back
/// into it - see where it is filled in.
type RefreshSlot = Rc<RefCell<Option<Refresh>>>;

/// One drawn arc, retained after painting so pointer hit-testing is a plain
/// geometric lookup rather than a re-walk of the tree on every mouse move.
#[derive(Clone, Copy)]
struct Segment {
    /// `None` for the synthetic "small files in this folder" slice, which
    /// stands for `UsageNode::own_size` and has no node of its own.
    node: Option<usize>,
    start: f64,
    end: f64,
    r_inner: f64,
    r_outer: f64,
    depth: usize,
}

struct View {
    tree: UsageTree,
    /// The node currently at the centre - clicking a directory zooms into it,
    /// clicking the centre goes back up.
    focus: usize,
    segments: Vec<Segment>,
    hover: Option<usize>,
}

/// Lays out one ring's worth of children and recurses outward.
///
/// Children are laid out largest-first so the eye lands on the biggest
/// consumer immediately, and each child's angular span is exactly its share
/// of the parent's total - which is the whole point of the visualisation:
/// area is proportional to bytes, at every depth.
#[derive(Clone, Copy)]
struct Rings {
    centre_radius: f64,
    ring_width: f64,
}

fn layout(
    tree: &UsageTree,
    node: usize,
    depth: usize,
    start: f64,
    sweep: f64,
    rings: Rings,
    out: &mut Vec<Segment>,
) {
    if depth >= RINGS {
        return;
    }
    let total = tree.nodes[node].size;
    if total == 0 {
        return;
    }

    let r_inner = rings.centre_radius + depth as f64 * rings.ring_width;
    let r_outer = r_inner + rings.ring_width;
    let mut angle = start;

    for child in tree.children_by_size(node) {
        let child_sweep = sweep * (tree.nodes[child].size as f64 / total as f64);
        if child_sweep < MIN_SEGMENT_RADIANS {
            continue;
        }
        out.push(Segment {
            node: Some(child),
            start: angle,
            end: angle + child_sweep,
            r_inner,
            r_outer,
            depth,
        });
        layout(tree, child, depth + 1, angle, child_sweep, rings, out);
        angle += child_sweep;
    }

    // Whatever is left of the parent's sweep is its own small files. Drawing
    // it explicitly - rather than leaving a gap - is what stops a folder of
    // ten thousand tiny files from looking empty.
    let own_sweep = sweep * (tree.nodes[node].own_size as f64 / total as f64);
    if own_sweep >= MIN_SEGMENT_RADIANS {
        out.push(Segment {
            node: None,
            start: angle,
            end: angle + own_sweep,
            r_inner,
            r_outer,
            depth,
        });
    }
}

/// Colour for a segment: hue from its angular position (so neighbours differ
/// and the wheel stays stable as the user zooms), saturation falling with
/// depth so outer rings recede and the big inner consumers dominate.
fn segment_rgb(segment: &Segment, hovered: bool) -> (f64, f64, f64) {
    let mid = (segment.start + segment.end) / 2.0;
    let hue = (mid / (2.0 * PI)).rem_euclid(1.0) * 360.0;
    let saturation = if segment.node.is_none() {
        0.0
    } else {
        (0.62 - segment.depth as f64 * 0.07).max(0.25)
    };
    let value = if hovered {
        1.0
    } else {
        (0.92 - segment.depth as f64 * 0.06).max(0.55)
    };
    hsv_to_rgb(hue, saturation, value)
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    if s <= f64::EPSILON {
        return (v, v, v);
    }
    let sector = (h / 60.0).rem_euclid(6.0);
    let i = sector.floor();
    let f = sector - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i as i32 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

/// Which segment (if any) is under a point, in widget coordinates.
fn segment_at(view: &View, cx: f64, cy: f64, x: f64, y: f64) -> Option<usize> {
    let dx = x - cx;
    let dy = y - cy;
    let radius = (dx * dx + dy * dy).sqrt();
    let angle = dy.atan2(dx).rem_euclid(2.0 * PI);
    // `layout` only ever emits angles within [0, 2pi) and `atan2` is
    // normalised to the same range, so no wrap-around handling is needed.
    view.segments.iter().position(|segment| {
        radius >= segment.r_inner
            && radius <= segment.r_outer
            && angle >= segment.start
            && angle <= segment.end
    })
}

pub fn show_disk_usage(parent: Option<&gtk::Window>, state: AppState) {
    let root = state.current_dir();

    let title = adw::WindowTitle::new("Disk Usage", &root.display().to_string());
    let header_bar = adw::HeaderBar::builder().title_widget(&title).build();

    let rescan_button = gtk::Button::from_icon_name("view-refresh-symbolic");
    rescan_button.set_tooltip_text(Some("Rescan"));
    header_bar.pack_end(&rescan_button);

    // Allocated (what the blocks actually cost, like `du`) vs apparent (the
    // logical length, like `ls`). The two diverge sharply for sparse files
    // and for directories full of tiny files - which is exactly the case
    // where "why is this folder so big?" gets asked - so it has to be
    // switchable rather than a silent choice.
    let apparent_toggle = gtk::ToggleButton::builder()
        .label("Apparent")
        .tooltip_text(
            "Show apparent size (file lengths) instead of allocated size (disk blocks used)",
        )
        .build();
    header_bar.pack_end(&apparent_toggle);

    let up_button = gtk::Button::from_icon_name("go-up-symbolic");
    up_button.set_tooltip_text(Some("Back to the enclosing folder"));
    up_button.set_sensitive(false);
    header_bar.pack_start(&up_button);

    // --- scanning state ---
    let spinner = gtk::Spinner::builder().spinning(true).build();
    spinner.set_size_request(32, 32);
    let progress_label = gtk::Label::new(Some("Scanning\u{2026}"));
    progress_label.add_css_class("dim-label");
    let cancel_button = gtk::Button::with_label("Cancel");
    cancel_button.set_halign(gtk::Align::Center);
    let scanning_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .build();
    scanning_box.append(&spinner);
    scanning_box.append(&progress_label);
    scanning_box.append(&cancel_button);

    // --- error state (the scan task itself failed, e.g. it panicked) ---
    // Without this, a failed scan left `receiver.recv().await` resolving to
    // an `Err` that the old code's `if let Ok(tree) = ...` silently
    // swallowed: the progress tick kept polling forever and the dialog sat
    // on the spinner page with no way out but to close it.
    let error_status = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title("Scan Failed")
        .build();
    let error_retry_button = gtk::Button::builder()
        .label("Retry")
        .halign(gtk::Align::Center)
        .css_classes(vec!["suggested-action".to_string()])
        .build();
    error_status.set_child(Some(&error_retry_button));

    // --- result state ---
    let drawing_area = gtk::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    let centre_label = gtk::Label::new(None);
    centre_label.add_css_class("dim-label");
    centre_label.set_margin_top(4);
    centre_label.set_margin_bottom(4);

    let chart_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    chart_box.append(&drawing_area);
    chart_box.append(&centre_label);

    let top_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    top_list.add_css_class("boxed-list");
    top_list.set_margin_top(8);
    top_list.set_margin_bottom(8);
    top_list.set_margin_start(8);
    top_list.set_margin_end(8);
    let top_scrolled = gtk::ScrolledWindow::builder()
        .child(&top_list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .width_request(300)
        .build();

    let result_paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&chart_box)
        .end_child(&top_scrolled)
        .position(600)
        .resize_start_child(true)
        .shrink_end_child(false)
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&scanning_box, Some("scanning"));
    stack.add_named(&result_paned, Some("result"));
    stack.add_named(&error_status, Some("error"));
    stack.set_visible_child_name("scanning");

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&stack));

    let window = adw::Window::builder()
        .default_width(940)
        .default_height(660)
        .modal(true)
        .content(&toolbar_view)
        .build();
    if let Some(parent) = parent {
        window.set_transient_for(Some(parent));
    }

    let view: Rc<RefCell<Option<View>>> = Rc::new(RefCell::new(None));

    // Escape closes, matching every other dialog in this app.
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

    // Tracks the in-flight scan's cancel flag and its progress-tick timer,
    // so closing the window mid-scan can stop both instead of leaving them
    // running in the background - see `start_scan` (where this is filled
    // in) and the `close_request` handler right below.
    type TickSlot = Rc<RefCell<Option<glib::SourceId>>>;
    /// A type alias per this project's convention for `clippy::type_complexity`.
    type ActiveScan = Rc<RefCell<Option<(Arc<ScanProgress>, TickSlot)>>>;
    let active_scan: ActiveScan = Rc::new(RefCell::new(None));

    let active_scan_for_close = active_scan.clone();
    window.connect_close_request(move |_| {
        if let Some((progress, tick_slot)) = active_scan_for_close.borrow_mut().take() {
            progress.cancel();
            // `.take()`, not a plain `.remove()`: if the scan's own result
            // handler wins this race and already removed the source, doing
            // it again here would panic (glib aborts on a double-remove).
            if let Some(id) = tick_slot.borrow_mut().take() {
                id.remove();
            }
        }
        glib::Propagation::Proceed
    });

    // --- drawing ---
    let view_for_draw = view.clone();
    drawing_area.set_draw_func(move |_, cr, width, height| {
        let mut borrowed = view_for_draw.borrow_mut();
        let Some(view) = borrowed.as_mut() else {
            return;
        };
        draw_sunburst(view, cr, width as f64, height as f64);
    });

    // --- hover highlight ---
    let motion = gtk::EventControllerMotion::new();
    let view_for_motion = view.clone();
    let area_for_motion = drawing_area.clone();
    let centre_label_for_motion = centre_label.clone();
    motion.connect_motion(move |_, x, y| {
        let cx = area_for_motion.width() as f64 / 2.0;
        let cy = area_for_motion.height() as f64 / 2.0;
        // The borrow is confined to this block: `set_label`/`queue_draw`
        // below can re-enter the draw func, which borrows the same cell.
        let changed = {
            let mut borrowed = view_for_motion.borrow_mut();
            let Some(view) = borrowed.as_mut() else {
                return;
            };
            let hit = segment_at(view, cx, cy, x, y);
            if hit == view.hover {
                None
            } else {
                view.hover = hit;
                Some(match hit.and_then(|i| view.segments.get(i).copied()) {
                    Some(segment) => match segment.node {
                        Some(node) => format!(
                            "{}  \u{2014}  {}",
                            view.tree.path_of(node).display(),
                            format_bytes(view.tree.nodes[node].size)
                        ),
                        None => "small files in this folder".to_string(),
                    },
                    None => String::new(),
                })
            }
        };
        if let Some(text) = changed {
            centre_label_for_motion.set_label(&text);
            area_for_motion.queue_draw();
        }
    });
    let view_for_leave = view.clone();
    let area_for_leave = drawing_area.clone();
    let centre_label_for_leave = centre_label.clone();
    motion.connect_leave(move |_| {
        if let Some(view) = view_for_leave.borrow_mut().as_mut() {
            view.hover = None;
        }
        centre_label_for_leave.set_label("");
        area_for_leave.queue_draw();
    });
    drawing_area.add_controller(motion);

    // Rebuilding the side list and the chart after the focus changes is the
    // same work whether the change came from a click, the Up button, or a
    // list row - so it lives in one closure every one of them calls.
    // `refresh` needs to be callable from the very rows it creates, so it
    // can't simply be captured by them - it doesn't exist yet at that point.
    // The slot is filled in immediately after construction and read back at
    // click time.
    let refresh_slot: RefreshSlot = Rc::new(RefCell::new(None));

    let refresh: Refresh = {
        let view = view.clone();
        let refresh_slot = refresh_slot.clone();
        let drawing_area = drawing_area.clone();
        let top_list = top_list.clone();
        let up_button = up_button.clone();
        let title = title.clone();
        let state = state.clone();
        Rc::new(move || {
            let (focus_path, rows, can_go_up, subtitle) = {
                let borrowed = view.borrow();
                let Some(view) = borrowed.as_ref() else {
                    return;
                };
                let focus = view.focus;
                let rows: Vec<(String, u64, Option<usize>, bool)> = view
                    .tree
                    .children_by_size(focus)
                    .into_iter()
                    // Empty folders carry no information in a list whose whole
                    // purpose is "what is big", and a home directory has many.
                    .filter(|child| view.tree.nodes[*child].size > 0)
                    .take(TOP_LIST_LEN)
                    .map(|child| {
                        (
                            view.tree.nodes[child].name.clone(),
                            view.tree.nodes[child].size,
                            Some(child),
                            view.tree.nodes[child].is_dir,
                        )
                    })
                    .collect();
                let total = view.tree.nodes[focus].size;
                let subtitle = format!(
                    "{}{}",
                    format_bytes(total),
                    if view.tree.cancelled {
                        " (partial - scan cancelled)"
                    } else {
                        ""
                    }
                );
                (
                    view.tree.path_of(focus),
                    rows,
                    view.tree.nodes[focus].parent.is_some(),
                    subtitle,
                )
            };

            title.set_title(&focus_path.display().to_string());
            title.set_subtitle(&subtitle);
            up_button.set_sensitive(can_go_up);

            while let Some(row) = top_list.first_child() {
                top_list.remove(&row);
            }
            let largest = rows.first().map(|r| r.1).unwrap_or(0).max(1);
            for (name, size, node, is_dir) in rows {
                let escaped = glib::markup_escape_text(&name);
                let row = adw::ActionRow::builder()
                    .title(escaped.as_str())
                    .subtitle(format_bytes(size))
                    .activatable(true)
                    .build();
                let icon = gtk::Image::from_icon_name(if is_dir {
                    "folder-symbolic"
                } else {
                    "text-x-generic-symbolic"
                });
                row.add_prefix(&icon);
                // A share bar makes "3 GiB of 200 GiB" legible at a glance in
                // a way a bare number next to another bare number is not.
                // `ProgressBar`, not `LevelBar`: a level bar renders as
                // discrete blocks against low/high/full offsets, which reads
                // as a battery gauge rather than a proportion.
                let bar = gtk::ProgressBar::builder()
                    .fraction((size as f64 / largest as f64).clamp(0.0, 1.0))
                    .width_request(70)
                    .valign(gtk::Align::Center)
                    .build();
                row.add_suffix(&bar);

                let view_for_row = view.clone();
                let state_for_row = state.clone();
                let refresh_slot_for_row = refresh_slot.clone();
                row.connect_activated(move |_| {
                    let Some(node) = node else { return };
                    enum Action {
                        Zoom,
                        Reveal(PathBuf),
                    }
                    let action = {
                        let mut borrowed = view_for_row.borrow_mut();
                        let Some(view) = borrowed.as_mut() else {
                            return;
                        };
                        if is_dir && !view.tree.nodes[node].children.is_empty() {
                            view.focus = node;
                            Action::Zoom
                        } else {
                            // A file, or a directory with nothing under it:
                            // reveal it in the file manager rather than
                            // zooming into an empty circle.
                            Action::Reveal(view.tree.path_of(node))
                        }
                    };
                    match action {
                        Action::Zoom => {
                            let refresh = refresh_slot_for_row.borrow().clone();
                            if let Some(refresh) = refresh {
                                refresh();
                            }
                        }
                        Action::Reveal(path) => state_for_row.navigate_and_select(path),
                    }
                });
                top_list.append(&row);
            }
            drawing_area.queue_draw();
        })
    };

    *refresh_slot.borrow_mut() = Some(refresh.clone());

    // --- click to zoom ---
    let click = gtk::GestureClick::new();
    let view_for_click = view.clone();
    let area_for_click = drawing_area.clone();
    let refresh_for_click = refresh.clone();
    click.connect_released(move |_, _, x, y| {
        let cx = area_for_click.width() as f64 / 2.0;
        let cy = area_for_click.height() as f64 / 2.0;
        let mut changed = false;
        {
            let mut borrowed = view_for_click.borrow_mut();
            let Some(view) = borrowed.as_mut() else {
                return;
            };
            let dx = x - cx;
            let dy = y - cy;
            let radius = (dx * dx + dy * dy).sqrt();
            let centre_radius = area_for_click.width().min(area_for_click.height()) as f64 / 2.0
                * 0.92
                * CENTRE_RADIUS_FRACTION;
            if radius <= centre_radius {
                // Clicking the middle is "go up", the same gesture Filelight
                // uses - no separate target to aim for.
                if let Some(parent) = view.tree.nodes[view.focus].parent {
                    view.focus = parent;
                    changed = true;
                }
            } else if let Some(hit) = segment_at(view, cx, cy, x, y)
                && let Some(node) = view.segments[hit].node
                && view.tree.nodes[node].is_dir
                && !view.tree.nodes[node].children.is_empty()
            {
                view.focus = node;
                changed = true;
            }
        }
        if changed {
            refresh_for_click();
        }
    });
    drawing_area.add_controller(click);

    let view_for_up = view.clone();
    let refresh_for_up = refresh.clone();
    up_button.connect_clicked(move |_| {
        let mut changed = false;
        {
            let mut borrowed = view_for_up.borrow_mut();
            if let Some(view) = borrowed.as_mut()
                && let Some(parent) = view.tree.nodes[view.focus].parent
            {
                view.focus = parent;
                changed = true;
            }
        }
        if changed {
            refresh_for_up();
        }
    });

    // --- the scan itself ---
    let start_scan: Refresh = {
        let view = view.clone();
        let stack = stack.clone();
        let progress_label = progress_label.clone();
        let cancel_button = cancel_button.clone();
        let refresh = refresh.clone();
        let root = root.clone();
        let apparent_toggle = apparent_toggle.clone();
        let active_scan = active_scan.clone();
        let error_status = error_status.clone();
        let rescan_button = rescan_button.clone();
        let scan_generation = Rc::new(std::cell::Cell::new(0u64));
        Rc::new(move || {
            // Cancel the previous scan and stop its timer before starting a
            // new one; its result handler is invalidated by the generation.
            if let Some((old_progress, old_tick)) = active_scan.borrow_mut().take() {
                old_progress.cancel();
                if let Some(id) = old_tick.borrow_mut().take() {
                    id.remove();
                }
            }
            let my_generation = scan_generation.get().wrapping_add(1);
            scan_generation.set(my_generation);
            let scan_generation = scan_generation.clone();
            rescan_button.set_sensitive(false);
            apparent_toggle.set_sensitive(false);
            let rescan_button_for_result = rescan_button.clone();
            let apparent_toggle_for_result = apparent_toggle.clone();
            stack.set_visible_child_name("scanning");
            let options = ScanOptions {
                size_mode: if apparent_toggle.is_active() {
                    SizeMode::Apparent
                } else {
                    SizeMode::Allocated
                },
                ..ScanOptions::default()
            };
            let progress = Arc::new(ScanProgress::default());

            let progress_for_cancel = progress.clone();
            // `connect_clicked` replaces any previous handler's effect only
            // for this scan's `ScanProgress`, so a cancel from an earlier
            // scan can't stop a newer one.
            let cancel_handler = cancel_button.connect_clicked(move |_| {
                progress_for_cancel.cancel();
            });

            let (sender, receiver) = async_channel::unbounded::<Result<UsageTree, String>>();
            let progress_for_task = progress.clone();
            let root_for_task = root.clone();
            crate::core::runtime::RUNTIME.spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    crate::core::disk_usage::scan(&root_for_task, &options, &progress_for_task)
                })
                .await;
                let outcome = match result {
                    Ok(tree) => Ok(tree),
                    Err(e) => {
                        tracing::error!("disk usage scan task failed: {e}");
                        Err(e.to_string())
                    }
                };
                let _ = sender.send(outcome).await;
            });

            // Counters are polled, not pushed: a scan touches ~170k
            // directories and a message per directory would cost more than
            // the scan itself.
            let progress_for_tick = progress.clone();
            let progress_label_for_tick = progress_label.clone();
            let tick =
                glib::source::timeout_add_local(std::time::Duration::from_millis(120), move || {
                    progress_label_for_tick.set_label(&format!(
                        "Scanning\u{2026}  {} folders, {} files, {}",
                        progress_for_tick.dirs.load(Ordering::Relaxed),
                        progress_for_tick.files.load(Ordering::Relaxed),
                        format_bytes(progress_for_tick.bytes.load(Ordering::Relaxed)),
                    ));
                    glib::ControlFlow::Continue
                });

            // Shared with the window's `close_request` handler above, so
            // closing the dialog mid-scan can cancel the walk and stop this
            // timer instead of leaving both running in the background.
            let tick_slot: TickSlot = Rc::new(RefCell::new(Some(tick)));
            *active_scan.borrow_mut() = Some((progress.clone(), tick_slot.clone()));

            let view_for_result = view.clone();
            let stack_for_result = stack.clone();
            let refresh_for_result = refresh.clone();
            let cancel_button_for_result = cancel_button.clone();
            let error_status_for_result = error_status.clone();
            glib::MainContext::default().spawn_local(async move {
                let outcome = receiver.recv().await;
                // `.take()`, not a plain `.remove()`: the `close_request`
                // handler may have already taken (and removed) this same
                // source if the window was closed while the scan was still
                // running - removing an already-removed `SourceId` panics.
                if let Some(id) = tick_slot.borrow_mut().take() {
                    id.remove();
                }
                cancel_button_for_result.disconnect(cancel_handler);
                if scan_generation.get() != my_generation {
                    // Superseded by a newer scan, which owns the UI now.
                    return;
                }
                rescan_button_for_result.set_sensitive(true);
                apparent_toggle_for_result.set_sensitive(true);
                match outcome {
                    Ok(Ok(tree)) => {
                        let root_index = tree.root;
                        *view_for_result.borrow_mut() = Some(View {
                            tree,
                            focus: root_index,
                            segments: Vec::new(),
                            hover: None,
                        });
                        stack_for_result.set_visible_child_name("result");
                        refresh_for_result();
                    }
                    Ok(Err(err)) => {
                        error_status_for_result.set_description(Some(err.as_str()));
                        stack_for_result.set_visible_child_name("error");
                    }
                    Err(_) => {
                        error_status_for_result
                            .set_description(Some("The scan task did not complete."));
                        stack_for_result.set_visible_child_name("error");
                    }
                }
            });
        })
    };

    let start_scan_for_rescan = start_scan.clone();
    rescan_button.connect_clicked(move |_| start_scan_for_rescan());

    // Switching what "size" means requires re-reading every inode, so it
    // re-runs the scan rather than trying to rescale existing numbers.
    let start_scan_for_toggle = start_scan.clone();
    apparent_toggle.connect_toggled(move |_| start_scan_for_toggle());

    let start_scan_for_retry = start_scan.clone();
    error_retry_button.connect_clicked(move |_| start_scan_for_retry());

    start_scan();
    window.present();
}

fn draw_sunburst(view: &mut View, cr: &gtk::cairo::Context, width: f64, height: f64) {
    let cx = width / 2.0;
    let cy = height / 2.0;
    let outer = width.min(height) / 2.0 * 0.92;
    let centre_radius = outer * CENTRE_RADIUS_FRACTION;
    let ring_width = (outer - centre_radius) / RINGS as f64;

    view.segments.clear();
    layout(
        &view.tree,
        view.focus,
        0,
        0.0,
        2.0 * PI,
        Rings {
            centre_radius,
            ring_width,
        },
        &mut view.segments,
    );

    for (index, segment) in view.segments.iter().enumerate() {
        let hovered = view.hover == Some(index);
        let (r, g, b) = segment_rgb(segment, hovered);
        cr.new_path();
        cr.arc(cx, cy, segment.r_outer, segment.start, segment.end);
        cr.arc_negative(cx, cy, segment.r_inner, segment.end, segment.start);
        cr.close_path();
        cr.set_source_rgb(r, g, b);
        let _ = cr.fill_preserve();
        // A hairline separator: without it, adjacent same-hue siblings merge
        // into one indistinguishable blob.
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
        cr.set_line_width(if hovered { 2.0 } else { 0.6 });
        let _ = cr.stroke();
    }

    // Centre disc: the focused folder, and the click target for going up.
    cr.new_path();
    cr.arc(cx, cy, centre_radius, 0.0, 2.0 * PI);
    cr.set_source_rgb(0.16, 0.16, 0.18);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let total = format_bytes(view.tree.nodes[view.focus].size);
    cr.set_source_rgb(0.95, 0.95, 0.95);
    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Bold,
    );
    cr.set_font_size((centre_radius * 0.32).clamp(9.0, 18.0));
    if let Ok(extents) = cr.text_extents(&total) {
        cr.move_to(cx - extents.width() / 2.0, cy + extents.height() / 2.0);
        let _ = cr.show_text(&total);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::disk_usage::UsageNode;

    fn test_rings() -> Rings {
        Rings {
            centre_radius: 10.0,
            ring_width: 20.0,
        }
    }

    fn tree_with(sizes: &[(u64, u64)]) -> UsageTree {
        // root + one child per (size, own_size) pair.
        let mut nodes = vec![UsageNode {
            name: "root".to_string(),
            parent: None,
            children: (1..=sizes.len()).collect(),
            is_dir: true,
            size: sizes.iter().map(|(s, _)| s).sum::<u64>(),
            own_size: 0,
            file_count: 0,
        }];
        for (index, (size, own)) in sizes.iter().enumerate() {
            nodes.push(UsageNode {
                name: format!("child{index}"),
                parent: Some(0),
                children: Vec::new(),
                is_dir: true,
                size: *size,
                own_size: *own,
                file_count: 0,
            });
        }
        UsageTree {
            nodes,
            root: 0,
            root_path: PathBuf::from("/root"),
            cancelled: false,
        }
    }

    #[test]
    fn segment_angles_are_proportional_to_size() {
        // 3:1 split must produce a 3:1 split of the circle - the entire
        // premise of the visualisation.
        let tree = tree_with(&[(300, 0), (100, 0)]);
        let mut segments = Vec::new();
        layout(&tree, 0, 0, 0.0, 2.0 * PI, test_rings(), &mut segments);

        let first = segments.iter().find(|s| s.node == Some(1)).unwrap();
        let second = segments.iter().find(|s| s.node == Some(2)).unwrap();
        let first_sweep = first.end - first.start;
        let second_sweep = second.end - second.start;
        assert!((first_sweep / second_sweep - 3.0).abs() < 1e-9);
        assert!((first_sweep + second_sweep - 2.0 * PI).abs() < 1e-9);
    }

    #[test]
    fn children_are_laid_out_largest_first_and_do_not_overlap() {
        let tree = tree_with(&[(100, 0), (500, 0), (200, 0)]);
        let mut segments = Vec::new();
        layout(&tree, 0, 0, 0.0, 2.0 * PI, test_rings(), &mut segments);

        let ring: Vec<&Segment> = segments.iter().filter(|s| s.depth == 0).collect();
        assert_eq!(ring.len(), 3);
        for pair in ring.windows(2) {
            assert!(
                pair[0].end - pair[1].start < 1e-9 && pair[1].start >= pair[0].end - 1e-9,
                "segments must tile the ring with no gap or overlap"
            );
            assert!(
                (pair[0].end - pair[0].start) >= (pair[1].end - pair[1].start),
                "largest first"
            );
        }
    }

    #[test]
    fn a_folders_own_small_files_get_their_own_slice() {
        // Half the folder's bytes are in files too small to be nodes; that
        // half must still be drawn, or the folder looks half empty.
        let mut tree = tree_with(&[(500, 0)]);
        tree.nodes[0].own_size = 500;
        tree.nodes[0].size = 1000;

        let mut segments = Vec::new();
        layout(&tree, 0, 0, 0.0, 2.0 * PI, test_rings(), &mut segments);

        let own = segments
            .iter()
            .find(|s| s.node.is_none())
            .expect("own_size must be drawn as its own slice");
        assert!((own.end - own.start - PI).abs() < 1e-9);
    }

    #[test]
    fn sub_pixel_segments_are_skipped() {
        // One enormous child and one negligible one: the negligible one must
        // not be emitted at all, or a real home directory would try to draw
        // tens of thousands of invisible arcs.
        let tree = tree_with(&[(1_000_000_000, 0), (1, 0)]);
        let mut segments = Vec::new();
        layout(&tree, 0, 0, 0.0, 2.0 * PI, test_rings(), &mut segments);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].node, Some(1));
    }

    #[test]
    fn depth_is_bounded_by_the_ring_count() {
        // A chain far deeper than RINGS must stop emitting once it runs out
        // of rings, rather than recursing to the bottom of the tree.
        let mut nodes = vec![UsageNode {
            name: "root".to_string(),
            parent: None,
            children: vec![1],
            is_dir: true,
            size: 100,
            own_size: 0,
            file_count: 0,
        }];
        for i in 1..=(RINGS * 3) {
            nodes.push(UsageNode {
                name: format!("d{i}"),
                parent: Some(i - 1),
                children: if i < RINGS * 3 {
                    vec![i + 1]
                } else {
                    Vec::new()
                },
                is_dir: true,
                size: 100,
                own_size: 0,
                file_count: 0,
            });
        }
        let tree = UsageTree {
            nodes,
            root: 0,
            root_path: PathBuf::from("/root"),
            cancelled: false,
        };

        let mut segments = Vec::new();
        layout(&tree, 0, 0, 0.0, 2.0 * PI, test_rings(), &mut segments);
        assert_eq!(segments.len(), RINGS);
        assert!(segments.iter().all(|s| s.depth < RINGS));
    }
}
