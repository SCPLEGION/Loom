use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gtk::prelude::*;

use crate::core::file_ops::TransferProgress;

/// How long a transfer must run before the bar appears; quick copies never
/// flash UI.
const SHOW_AFTER: Duration = Duration::from_millis(500);
const POLL_EVERY: Duration = Duration::from_millis(100);

struct Active {
    token: u64,
    progress: Arc<TransferProgress>,
    verb: &'static str,
}

struct Inner {
    root: gtk::Box,
    label: gtk::Label,
    bar: gtk::ProgressBar,
    cancel: gtk::Button,
    /// Every transfer currently running, keyed by its token.
    active: RefCell<Vec<Active>>,
    next_token: Cell<u64>,
    /// Whether the 100 ms refresh timer is currently scheduled.
    polling: Cell<bool>,
}

/// "Copying 3 of 120 - 45%" strip with a progress bar and a Cancel button.
/// Hidden until a transfer has been running for `SHOW_AFTER`; the window
/// only has to pack `widget()` somewhere and hand the bar to
/// `AppState::set_transfer_widget`. Several transfers may run at once: the
/// strip then shows "N operations", Cancel stops all of them, and it hides
/// only when the last one ends.
#[derive(Clone)]
pub struct TransferProgressBar(Rc<Inner>);

impl TransferProgressBar {
    pub fn new() -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .visible(false)
            .build();
        let label = gtk::Label::builder()
            .halign(gtk::Align::Start)
            .xalign(0.0)
            .build();
        let bar = gtk::ProgressBar::builder()
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let cancel = gtk::Button::builder().label("Cancel").build();
        root.append(&label);
        root.append(&bar);
        root.append(&cancel);

        let inner = Rc::new(Inner {
            root,
            label,
            bar,
            cancel,
            active: RefCell::new(Vec::new()),
            next_token: Cell::new(0),
            polling: Cell::new(false),
        });
        let weak = Rc::downgrade(&inner);
        inner.cancel.connect_clicked(move |button| {
            if let Some(inner) = weak.upgrade() {
                for a in inner.active.borrow().iter() {
                    a.progress.cancel.store(true, Ordering::Relaxed);
                }
                button.set_sensitive(false);
            }
        });
        Self(inner)
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.0.root
    }

    /// Starts tracking `progress`; returns a token to pass to `end`.
    pub fn begin(&self, progress: Arc<TransferProgress>, verb: &'static str) -> u64 {
        let inner = &self.0;
        let token = inner.next_token.get() + 1;
        inner.next_token.set(token);
        inner.active.borrow_mut().push(Active {
            token,
            progress,
            verb,
        });
        inner.cancel.set_sensitive(true);

        if !inner.polling.replace(true) {
            let poll_inner = inner.clone();
            glib::timeout_add_local(POLL_EVERY, move || {
                if poll_inner.active.borrow().is_empty() {
                    poll_inner.polling.set(false);
                    return glib::ControlFlow::Break;
                }
                if poll_inner.root.is_visible() {
                    refresh(&poll_inner);
                }
                glib::ControlFlow::Continue
            });
        }
        let show_inner = inner.clone();
        glib::timeout_add_local_once(SHOW_AFTER, move || {
            if show_inner.active.borrow().iter().any(|a| a.token == token) {
                refresh(&show_inner);
                show_inner.root.set_visible(true);
            }
        });
        token
    }

    /// Stops tracking the transfer identified by `token`; the bar hides
    /// once the last one has finished.
    pub fn end(&self, token: u64) {
        let inner = &self.0;
        inner.active.borrow_mut().retain(|a| a.token != token);
        if inner.active.borrow().is_empty() {
            inner.root.set_visible(false);
            inner.cancel.set_sensitive(true);
        }
    }
}

impl Default for TransferProgressBar {
    fn default() -> Self {
        Self::new()
    }
}

/// Creates the strip, registers it with `state` and returns the widget to
/// pack into the tab (the one-line hook `ui::window` needs).
pub fn attach_to(state: &crate::core::app_state::AppState) -> gtk::Box {
    let bar = TransferProgressBar::new();
    state.set_transfer_widget(&bar);
    bar.widget().clone()
}

/// One running transfer's counters, for [`summarize`].
struct Snapshot {
    verb: &'static str,
    fraction: f64,
    done: u64,
    total: u64,
}

/// Overall fraction and label for the strip: the single transfer's own
/// "Verb d of t - p%" text, or "N operations - p%" (mean fraction) for more.
fn summarize(items: &[Snapshot]) -> (f64, String) {
    if items.is_empty() {
        return (0.0, String::new());
    }
    let fraction = items.iter().map(|i| i.fraction).sum::<f64>() / items.len() as f64;
    let percent = (fraction * 100.0).round() as u32;
    let text = if let [one] = items {
        let done = one.done.min(one.total);
        if one.total > 0 {
            format!("{} {done} of {} \u{2014} {percent}%", one.verb, one.total)
        } else {
            format!("{}\u{2026} {percent}%", one.verb)
        }
    } else {
        format!("{} operations \u{2014} {percent}%", items.len())
    };
    (fraction, text)
}

fn refresh(inner: &Inner) {
    let snaps: Vec<Snapshot> = inner
        .active
        .borrow()
        .iter()
        .map(|a| Snapshot {
            verb: a.verb,
            fraction: a.progress.fraction(),
            done: a.progress.files_done.load(Ordering::Relaxed),
            total: a.progress.files_total.load(Ordering::Relaxed),
        })
        .collect();
    let (fraction, text) = summarize(&snaps);
    inner.bar.set_fraction(fraction);
    inner.label.set_label(&text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(fraction: f64, done: u64, total: u64) -> Snapshot {
        Snapshot {
            verb: "Copying",
            fraction,
            done,
            total,
        }
    }

    #[test]
    fn single_transfer_shows_its_own_counts() {
        let (f, t) = summarize(&[snap(0.5, 3, 6)]);
        assert_eq!(f, 0.5);
        assert!(t.starts_with("Copying 3 of 6"), "{t}");
    }

    #[test]
    fn several_transfers_collapse_to_an_operation_count() {
        let (f, t) = summarize(&[snap(0.2, 1, 5), snap(0.6, 3, 5)]);
        assert!((f - 0.4).abs() < 1e-9);
        assert!(t.starts_with("2 operations"), "{t}");
    }
}
