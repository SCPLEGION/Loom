//! Shared drag-and-drop helpers: hover feedback (`.drop-target` CSS class),
//! the Ctrl-means-copy rule, and list-box drop targets for the sidebar.

use std::path::PathBuf;

use gtk::prelude::*;

use crate::core::app_state::AppState;

/// CSS class added to whatever would receive the drop (rule in
/// `theme::install_base_css`).
pub const DROP_CLASS: &str = "drop-target";

/// Whether Ctrl is held right now (fallback only: unreliable on Wayland). A drop carries no modifier state of its
/// own, so ask the seat's keyboard - the drop callback runs while the key is
/// still down.
pub fn ctrl_held() -> bool {
    gtk::gdk::Display::default()
        .and_then(|d| d.default_seat())
        .and_then(|s| s.keyboard())
        .is_some_and(|k| {
            k.modifier_state()
                .contains(gtk::gdk::ModifierType::CONTROL_MASK)
        })
}

/// A drop target for file lists that accepts COPY and MOVE (GTK picks
/// MOVE by default). GTK resolves the action itself - Ctrl during an internal drag
/// selects COPY - so the drop handler only has to ask [`copy_requested`].
pub fn new_file_drop_target() -> gtk::DropTarget {
    gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE,
    )
}

/// Pure decision: copy or move, given the action GTK resolved for an
/// internal drag (`selected`), the actions an external source offers
/// (`offered`) and a lazy Ctrl check used only when nothing decides it.
pub fn wants_copy(
    selected: Option<gtk::gdk::DragAction>,
    offered: gtk::gdk::DragAction,
    ctrl: impl FnOnce() -> bool,
) -> bool {
    use gtk::gdk::DragAction;
    if let Some(sel) = selected {
        if sel == DragAction::COPY {
            return true;
        }
        if sel == DragAction::MOVE {
            return false;
        }
    }
    let can_copy = offered.contains(DragAction::COPY);
    let can_move = offered.contains(DragAction::MOVE);
    match (can_copy, can_move) {
        (true, false) => true,
        (false, true) => false,
        _ => ctrl(),
    }
}

/// Whether the drop currently being handled by `target` should copy.
pub fn copy_requested(target: &gtk::DropTarget) -> bool {
    let drop = target.current_drop();
    let selected = drop
        .as_ref()
        .and_then(|d| d.drag())
        .map(|drag| drag.selected_action());
    let offered = drop
        .as_ref()
        .map(|d| d.actions())
        .unwrap_or(gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
    wants_copy(selected, offered, ctrl_held)
}

/// Copies `sources` into `dest` when `copy`, otherwise moves them. Goes
/// through the same public `AppState` entry points as paste / Move To.
pub fn transfer(state: &AppState, sources: Vec<PathBuf>, dest: PathBuf, copy: bool) {
    if copy {
        state.copy_paths_into(sources, dest);
    } else {
        state.move_paths_into(sources, dest);
    }
}

/// Highlights the target's widget while a drag hovers it, if `is_target`
/// says this widget is a valid destination right now.
pub fn highlight_on_hover(target: &gtk::DropTarget, is_target: impl Fn() -> bool + 'static) {
    target.connect_current_drop_notify(move |t| {
        let Some(widget) = t.widget() else {
            return;
        };
        if t.current_drop().is_some() && is_target() {
            widget.add_css_class(DROP_CLASS);
        } else {
            widget.remove_css_class(DROP_CLASS);
        }
    });
}

/// Makes the rows of `list_box` accept file drops. `resolve` maps a row
/// index to the folder it stands for (`None` = not a drop destination).
pub fn accept_file_drops_on_rows(
    list_box: &gtk::ListBox,
    state: AppState,
    resolve: impl Fn(usize) -> Option<PathBuf> + 'static,
) {
    let resolve = std::rc::Rc::new(resolve);
    let hovered: std::rc::Rc<std::cell::RefCell<Option<gtk::ListBoxRow>>> = Default::default();

    let clear = {
        let hovered = hovered.clone();
        move || {
            if let Some(row) = hovered.borrow_mut().take() {
                row.remove_css_class(DROP_CLASS);
            }
        }
    };

    let motion = gtk::DropControllerMotion::new();
    let resolve_motion = resolve.clone();
    let hovered_motion = hovered.clone();
    let clear_motion = clear.clone();
    motion.connect_motion(move |c, _, y| {
        let Some(list_box) = c.widget().and_downcast::<gtk::ListBox>() else {
            return;
        };
        let row = list_box
            .row_at_y(y as i32)
            .filter(|r| r.index() >= 0 && resolve_motion(r.index() as usize).is_some());
        if *hovered_motion.borrow() == row {
            return;
        }
        clear_motion();
        if let Some(row) = row {
            row.add_css_class(DROP_CLASS);
            *hovered_motion.borrow_mut() = Some(row);
        }
    });
    let clear_leave = clear.clone();
    motion.connect_leave(move |_| clear_leave());
    list_box.add_controller(motion);

    let target = new_file_drop_target();
    target.connect_drop(move |t, value, _, y| {
        clear();
        let Some(list_box) = t.widget().and_downcast::<gtk::ListBox>() else {
            return false;
        };
        let Some(dest) = list_box
            .row_at_y(y as i32)
            .filter(|r| r.index() >= 0)
            .and_then(|r| resolve(r.index() as usize))
        else {
            return false;
        };
        let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let sources: Vec<PathBuf> = file_list.files().iter().filter_map(|f| f.path()).collect();
        if sources.is_empty() {
            return false;
        }
        transfer(&state, sources, dest, copy_requested(t));
        true
    });
    list_box.add_controller(target);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::gdk::DragAction as A;

    #[test]
    fn negotiated_action_wins_over_ctrl() {
        assert!(wants_copy(Some(A::COPY), A::COPY | A::MOVE, || false));
        assert!(!wants_copy(Some(A::MOVE), A::COPY | A::MOVE, || true));
    }

    #[test]
    fn single_offered_action_decides_and_ctrl_is_last_resort() {
        assert!(wants_copy(None, A::COPY, || false));
        assert!(!wants_copy(None, A::MOVE, || true));
        assert!(wants_copy(None, A::COPY | A::MOVE, || true));
        assert!(!wants_copy(None, A::COPY | A::MOVE, || false));
    }
}
