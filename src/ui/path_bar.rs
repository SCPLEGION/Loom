//! Breadcrumb location bar: one flat button per path segment, swapping to a
//! plain text entry (Ctrl+L, the edit button, or a click on empty space) for
//! typing a path. The entry itself, including its Tab completion and Escape
//! handling, is owned by the caller; this module only wraps and shows it.

use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;

/// Splits `path` into breadcrumb segments `(label, full path)`.
///
/// A path under `home` starts at a "Home" segment (the home directory itself)
/// followed by the components below it; anything else starts at "/".
pub fn segments(path: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let rest: PathBuf;
    let mut acc: PathBuf;
    if home != Path::new("/") && !home.as_os_str().is_empty() && path.starts_with(home) {
        out.push(("Home".to_string(), home.to_path_buf()));
        acc = home.to_path_buf();
        rest = path
            .strip_prefix(home)
            .unwrap_or(Path::new(""))
            .to_path_buf();
    } else {
        out.push(("/".to_string(), PathBuf::from("/")));
        acc = PathBuf::from("/");
        rest = path.strip_prefix("/").unwrap_or(path).to_path_buf();
    }
    for component in rest.components() {
        if let Component::Normal(name) = component {
            acc.push(name);
            out.push((name.to_string_lossy().into_owned(), acc.clone()));
        }
    }
    out
}

/// Window title for a folder: "Home" for the home directory, "Root" for `/`,
/// otherwise the folder's name.
pub fn folder_title(dir: &Path, home: &Path) -> String {
    if dir == Path::new("/") {
        "Root".to_string()
    } else if dir == home {
        "Home".to_string()
    } else {
        dir.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string())
    }
}

/// Window subtitle: "1 item" / "12 items".
pub fn items_subtitle(count: u32) -> String {
    if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

type NavigateFn = Rc<dyn Fn(PathBuf)>;
type CurrentDirFn = Rc<dyn Fn() -> PathBuf>;

/// The breadcrumb/entry switcher. Cheap to clone (shared handles).
#[derive(Clone)]
pub struct PathBar {
    stack: gtk::Stack,
    entry: gtk::Entry,
    segments_box: gtk::Box,
    scroller: gtk::ScrolledWindow,
    navigate: Rc<RefCell<Option<NavigateFn>>>,
    current_dir: Rc<RefCell<Option<CurrentDirFn>>>,
    shown: Rc<RefCell<Option<PathBuf>>>,
    /// The last (current-folder) segment button, and whether it is drawn
    /// as selected (an empty-space click selected the folder).
    current_button: Rc<RefCell<Option<gtk::Button>>>,
    current_selected: Rc<std::cell::Cell<bool>>,
}

impl PathBar {
    pub fn new(entry: &gtk::Entry) -> Self {
        let segments_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .hexpand(true)
            .build();
        segments_box.add_css_class("path-bar");
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .child(&segments_box)
            .build();
        let edit_button = gtk::Button::from_icon_name("document-edit-symbolic");
        edit_button.add_css_class("flat");
        edit_button.set_tooltip_text(Some("Edit Location (Ctrl+L)"));
        edit_button.update_property(&[gtk::accessible::Property::Label("Edit Location")]);

        let bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .hexpand(true)
            .build();
        bar.append(&scroller);
        bar.append(&edit_button);

        let stack = gtk::Stack::builder().hexpand(true).build();
        stack.add_named(&bar, Some("bar"));
        stack.add_named(entry, Some("entry"));
        stack.set_visible_child_name("bar");

        entry.update_property(&[gtk::accessible::Property::Label("Location")]);

        let this = Self {
            stack,
            entry: entry.clone(),
            segments_box,
            scroller: scroller.clone(),
            navigate: Rc::new(RefCell::new(None)),
            current_dir: Rc::new(RefCell::new(None)),
            shown: Rc::new(RefCell::new(None)),
            current_button: Rc::new(RefCell::new(None)),
            current_selected: Rc::new(std::cell::Cell::new(false)),
        };

        let for_button = this.clone();
        edit_button.connect_clicked(move |_| for_button.start_edit());

        // A click on empty space (anything the segment buttons did not
        // claim) starts editing.
        let for_click = this.clone();
        let click = gtk::GestureClick::new();
        click.set_button(1);
        click.connect_released(move |_, _, _, _| for_click.start_edit());
        scroller.add_controller(click);

        let for_focus = this.clone();
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| for_focus.leave_edit(true));
        entry.add_controller(focus);

        let for_activate = this.clone();
        entry.connect_activate(move |_| for_activate.leave_edit(false));

        this
    }

    /// The widget to place in the navigation row.
    pub fn widget(&self) -> &gtk::Stack {
        &self.stack
    }

    pub fn connect_navigate(&self, f: impl Fn(PathBuf) + 'static) {
        *self.navigate.borrow_mut() = Some(Rc::new(f));
    }

    /// Source of truth for the shown path (the tab's current directory).
    pub fn connect_current_dir(&self, f: impl Fn() -> PathBuf + 'static) {
        *self.current_dir.borrow_mut() = Some(Rc::new(f));
    }

    /// Highlights the last segment as selected (or not). Survives rebuilds.
    pub fn set_current_selected(&self, on: bool) {
        self.current_selected.set(on);
        if let Some(button) = self.current_button.borrow().as_ref() {
            if on {
                button.add_css_class("selected-dir");
            } else {
                button.remove_css_class("selected-dir");
            }
        }
    }

    pub fn is_editing(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("entry")
    }

    pub fn start_edit(&self) {
        self.stack.set_visible_child_name("entry");
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }

    /// `discard`: reset the entry to the real directory. Activation passes
    /// `false` because the entry's own activate handler still has to read
    /// the typed text.
    fn leave_edit(&self, discard: bool) {
        if !self.is_editing() {
            return;
        }
        self.stack.set_visible_child_name("bar");
        // Leaving without activation abandons whatever was typed: show the
        // real directory again. Only touched when it differs, so the
        // entry's changed handler can't be re-triggered needlessly.
        let current = self.current_dir.borrow().clone();
        if discard && let Some(current) = current {
            let text = current().display().to_string();
            if self.entry.text() != text {
                self.entry.set_text(&text);
            }
        }
        self.refresh();
    }

    /// Rebuilds the breadcrumbs from the current directory if it changed.
    pub fn refresh(&self) {
        let Some(current) = self.current_dir.borrow().clone() else {
            return;
        };
        let dir = current();
        if self.shown.borrow().as_deref() == Some(dir.as_path()) {
            return;
        }
        self.rebuild(&dir);
        *self.shown.borrow_mut() = Some(dir);
    }

    fn rebuild(&self, dir: &Path) {
        while let Some(child) = self.segments_box.first_child() {
            self.segments_box.remove(&child);
        }
        let home = directories::BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_default();
        let parts = segments(dir, &home);
        let last = parts.len().saturating_sub(1);
        *self.current_button.borrow_mut() = None;
        for (i, (label, path)) in parts.into_iter().enumerate() {
            if i > 0 {
                let sep = gtk::Image::from_icon_name("go-next-symbolic");
                sep.add_css_class("dim-label");
                sep.set_pixel_size(12);
                self.segments_box.append(&sep);
            }
            let button = gtk::Button::new();
            button.add_css_class("flat");
            if label == "Home" && i == 0 && path != Path::new("/") {
                let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                content.append(&gtk::Image::from_icon_name("user-home-symbolic"));
                content.append(&gtk::Label::new(Some(&label)));
                button.set_child(Some(&content));
            } else {
                button.set_label(&label);
            }
            button.set_tooltip_text(Some(&path.display().to_string()));
            if i == last {
                button.add_css_class("current");
                if self.current_selected.get() {
                    button.add_css_class("selected-dir");
                }
                *self.current_button.borrow_mut() = Some(button.clone());
            }
            let navigate = self.navigate.clone();
            button.connect_clicked(move |_| {
                let f = navigate.borrow().clone();
                if let Some(f) = f {
                    f(path.clone());
                }
            });
            self.segments_box.append(&button);
        }

        // Keep the current (last) segment in view once layout has settled.
        let adjustment = self.scroller.hadjustment();
        glib::source::idle_add_local_once(move || {
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(path: &str, home: &str) -> Vec<String> {
        segments(Path::new(path), Path::new(home))
            .into_iter()
            .map(|(l, _)| l)
            .collect()
    }

    #[test]
    fn home_itself_is_a_single_home_segment() {
        let s = segments(Path::new("/home/u"), Path::new("/home/u"));
        assert_eq!(s, vec![("Home".to_string(), PathBuf::from("/home/u"))]);
    }

    #[test]
    fn root_is_a_single_slash_segment() {
        let s = segments(Path::new("/"), Path::new("/home/u"));
        assert_eq!(s, vec![("/".to_string(), PathBuf::from("/"))]);
    }

    #[test]
    fn nested_under_home_starts_at_home() {
        let s = segments(Path::new("/home/u/a/b"), Path::new("/home/u"));
        assert_eq!(
            s,
            vec![
                ("Home".to_string(), PathBuf::from("/home/u")),
                ("a".to_string(), PathBuf::from("/home/u/a")),
                ("b".to_string(), PathBuf::from("/home/u/a/b")),
            ]
        );
    }

    #[test]
    fn outside_home_starts_at_root() {
        let s = segments(Path::new("/usr/share"), Path::new("/home/u"));
        assert_eq!(
            s,
            vec![
                ("/".to_string(), PathBuf::from("/")),
                ("usr".to_string(), PathBuf::from("/usr")),
                ("share".to_string(), PathBuf::from("/usr/share")),
            ]
        );
    }

    #[test]
    fn trailing_slash_is_ignored() {
        assert_eq!(labels("/home/u/a/", "/home/u"), vec!["Home", "a"]);
        assert_eq!(labels("/usr/", "/home/u"), vec!["/", "usr"]);
    }

    #[test]
    fn sibling_with_home_as_string_prefix_is_not_under_home() {
        assert_eq!(
            labels("/home/user2/x", "/home/u"),
            vec!["/", "home", "user2", "x"]
        );
    }

    #[test]
    fn titles() {
        let home = Path::new("/home/u");
        assert_eq!(folder_title(Path::new("/"), home), "Root");
        assert_eq!(folder_title(home, home), "Home");
        assert_eq!(folder_title(Path::new("/home/u/Music"), home), "Music");
        assert_eq!(folder_title(Path::new("/usr"), home), "usr");
    }

    #[test]
    fn subtitles() {
        assert_eq!(items_subtitle(0), "0 items");
        assert_eq!(items_subtitle(1), "1 item");
        assert_eq!(items_subtitle(12), "12 items");
    }
}
