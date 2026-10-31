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

struct Inner {
    root: gtk::Box,
    label: gtk::Label,
    bar: gtk::ProgressBar,
    cancel: gtk::Button,
    current: RefCell<Option<Arc<TransferProgress>>>,
    /// Identifies the transfer being shown; bumped on `end` so stale
    /// timers of a finished transfer stop themselves.
    token: Cell<u64>,
}

/// "Copying 3 of 120 - 45%" strip with a progress bar and a Cancel button.
/// Hidden until a transfer has been running for `SHOW_AFTER`; the window
/// only has to pack `widget()` somewhere and hand the bar to
/// `AppState::set_transfer_widget`.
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
            current: RefCell::new(None),
            token: Cell::new(0),
        });
        let weak = Rc::downgrade(&inner);
        inner.cancel.connect_clicked(move |button| {
            if let Some(inner) = weak.upgrade()
                && let Some(progress) = inner.current.borrow().as_ref()
            {
                progress.cancel.store(true, Ordering::Relaxed);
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
        let token = inner.token.get() + 1;
        inner.token.set(token);
        *inner.current.borrow_mut() = Some(progress);
        inner.cancel.set_sensitive(true);
        inner.bar.set_fraction(0.0);

        let poll_inner = inner.clone();
        glib::timeout_add_local(POLL_EVERY, move || {
            if poll_inner.token.get() != token {
                return glib::ControlFlow::Break;
            }
            if poll_inner.root.is_visible()
                && let Some(p) = poll_inner.current.borrow().as_ref()
            {
                update(&poll_inner, p, verb);
            }
            glib::ControlFlow::Continue
        });
        let show_inner = inner.clone();
        glib::timeout_add_local_once(SHOW_AFTER, move || {
            if show_inner.token.get() == token {
                if let Some(p) = show_inner.current.borrow().as_ref() {
                    update(&show_inner, p, verb);
                }
                show_inner.root.set_visible(true);
            }
        });
        token
    }

    /// Hides the bar once the transfer identified by `token` has finished.
    pub fn end(&self, token: u64) {
        let inner = &self.0;
        if inner.token.get() == token {
            inner.token.set(token + 1);
            *inner.current.borrow_mut() = None;
            inner.root.set_visible(false);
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

fn update(inner: &Inner, progress: &TransferProgress, verb: &str) {
    let fraction = progress.fraction();
    inner.bar.set_fraction(fraction);
    let total = progress.files_total.load(Ordering::Relaxed);
    let done = progress.files_done.load(Ordering::Relaxed).min(total);
    let percent = (fraction * 100.0).round() as u32;
    let text = if total > 0 {
        format!("{verb} {done} of {total} \u{2014} {percent}%")
    } else {
        format!("{verb}\u{2026} {percent}%")
    };
    inner.label.set_label(&text);
}
