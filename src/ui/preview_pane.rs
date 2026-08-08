//! Preview pane: shows the currently-selected file's content - syntax-
//! highlighted for text/code (via `syntect`, previously a declared-but-
//! unused dependency), full-size for images, empty otherwise. Toggleable
//! from the View menu (`win.show-preview`), wired up by `window.rs`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use gio::prelude::*;
use gtk::prelude::*;

// Text files above this size aren't highlighted/previewed - keeps the
// (CPU-bound, off-main-thread but still real) highlighting cost bounded
// regardless of what the user selects.
const PREVIEW_MAX_TEXT_BYTES: u64 = 512 * 1024;

type Rgb = (u8, u8, u8);
type TagCache = Rc<RefCell<HashMap<Rgb, gtk::TextTag>>>;

struct SyntaxAssets {
    syntax_set: syntect::parsing::SyntaxSet,
    theme: syntect::highlighting::Theme,
}

/// Built once, on first use, and reused for the app's lifetime -
/// `SyntaxSet::load_defaults_newlines()` parses several hundred bundled
/// syntax definitions and isn't cheap enough to redo per file selection.
fn syntax_assets() -> &'static SyntaxAssets {
    static ASSETS: OnceLock<SyntaxAssets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let syntax_set = syntect::parsing::SyntaxSet::load_defaults_newlines();
        let theme_set = syntect::highlighting::ThemeSet::load_defaults();
        let theme = theme_set
            .themes
            .get("base16-ocean.dark")
            .or_else(|| theme_set.themes.values().next())
            .expect("syntect ships at least one default theme")
            .clone();
        SyntaxAssets { syntax_set, theme }
    })
}

struct PreviewSpan {
    text: String,
    color: Rgb,
}

/// Highlights `content` (already read from `path`) into a flat list of
/// same-colored text runs, in document order. Pure/CPU-only - callers run
/// this off the GTK main thread, matching this app's convention of never
/// blocking the UI thread on file I/O or CPU-bound work.
fn highlight_text(path: &Path, content: &str) -> Vec<PreviewSpan> {
    let assets = syntax_assets();
    let syntax = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(|ext| assets.syntax_set.find_syntax_by_extension(ext))
        .unwrap_or_else(|| assets.syntax_set.find_syntax_plain_text());
    let mut highlighter = syntect::easy::HighlightLines::new(syntax, &assets.theme);
    let mut spans = Vec::new();
    for line in syntect::util::LinesWithEndings::from(content) {
        let Ok(ranges) = highlighter.highlight_line(line, &assets.syntax_set) else {
            spans.push(PreviewSpan {
                text: line.to_string(),
                color: (200, 200, 200),
            });
            continue;
        };
        for (style, text) in ranges {
            spans.push(PreviewSpan {
                text: text.to_string(),
                color: (style.foreground.r, style.foreground.g, style.foreground.b),
            });
        }
    }
    spans
}

pub struct PreviewController {
    stack: gtk::Stack,
    text_view: gtk::TextView,
    picture: gtk::Picture,
    tag_cache: TagCache,
    // Bumped on every `show()` call; an in-flight async highlight result
    // checks it before applying itself, so rapid selection changes (e.g.
    // holding an arrow key through a long list) never let a slow, stale
    // highlight overwrite a newer, already-displayed one.
    generation: Rc<Cell<u64>>,
}

impl PreviewController {
    /// Updates the preview for `path` (pass `None` to clear it - e.g. no
    /// selection, or more than one item selected). No-op-safe to call on
    /// every selection change.
    pub fn show(&self, path: Option<PathBuf>) {
        self.generation.set(self.generation.get() + 1);
        let my_generation = self.generation.get();

        let Some(path) = path else {
            self.stack.set_visible_child_name("empty");
            return;
        };
        if path.is_dir() {
            self.stack.set_visible_child_name("empty");
            return;
        }

        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (content_type, _uncertain) = gio::content_type_guess(Some(&name), None::<&[u8]>);
        let mime = gio::content_type_get_mime_type(&content_type);
        let is_image = mime.as_deref().is_some_and(|m| m.starts_with("image/"));
        let is_text = mime.as_deref().is_some_and(|m| m.starts_with("text/"));

        if is_image {
            match gtk::gdk::Texture::from_filename(&path) {
                Ok(texture) => {
                    self.picture.set_paintable(Some(&texture));
                    self.stack.set_visible_child_name("image");
                }
                Err(_) => self.stack.set_visible_child_name("empty"),
            }
            return;
        }

        if !is_text || size == 0 || size > PREVIEW_MAX_TEXT_BYTES {
            self.stack.set_visible_child_name("empty");
            return;
        }

        let (sender, receiver) = async_channel::unbounded::<Option<Vec<PreviewSpan>>>();
        let path_for_task = path.clone();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = tokio::fs::read(&path_for_task).await.ok().map(|bytes| {
                let content = String::from_utf8_lossy(&bytes).into_owned();
                highlight_text(&path_for_task, &content)
            });
            let _ = sender.send(result).await;
        });

        let text_view = self.text_view.clone();
        let stack = self.stack.clone();
        let tag_cache = self.tag_cache.clone();
        let generation = self.generation.clone();
        glib::MainContext::default().spawn_local(async move {
            let Ok(spans) = receiver.recv().await else {
                return;
            };
            // A newer `show()` call has since superseded this request -
            // discard the stale result instead of overwriting a
            // newer/correct preview with an outdated one.
            if generation.get() != my_generation {
                return;
            }
            let Some(spans) = spans else {
                stack.set_visible_child_name("empty");
                return;
            };

            let buffer = text_view.buffer();
            buffer.set_text("");
            let mut iter = buffer.end_iter();
            for span in spans {
                let start_offset = iter.offset();
                buffer.insert(&mut iter, &span.text);
                let tag = {
                    let mut cache = tag_cache.borrow_mut();
                    cache
                        .entry(span.color)
                        .or_insert_with(|| {
                            let rgba = gtk::gdk::RGBA::new(
                                span.color.0 as f32 / 255.0,
                                span.color.1 as f32 / 255.0,
                                span.color.2 as f32 / 255.0,
                                1.0,
                            );
                            let tag = gtk::TextTag::builder().foreground_rgba(&rgba).build();
                            buffer.tag_table().add(&tag);
                            tag
                        })
                        .clone()
                };
                let start_iter = buffer.iter_at_offset(start_offset);
                iter = buffer.end_iter();
                buffer.apply_tag(&tag, &start_iter, &iter);
            }
            stack.set_visible_child_name("text");
        });
    }
}

/// Builds the preview panel widget plus its controller. The widget is a
/// `gtk::Stack` switching between an empty placeholder, a syntax-
/// highlighted text view, and a full-size image - `window.rs` places it in
/// a `Paned` next to the file view and toggles its visibility from the
/// View menu.
pub fn build_preview_pane() -> (gtk::Widget, PreviewController) {
    let empty_label = gtk::Label::builder()
        .label("No Preview")
        .css_classes(vec!["dim-label".to_string()])
        .build();

    let text_view = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .left_margin(8)
        .right_margin(8)
        .top_margin(8)
        .bottom_margin(8)
        .build();
    let text_scrolled = gtk::ScrolledWindow::builder().child(&text_view).build();

    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&empty_label, Some("empty"));
    stack.add_named(&text_scrolled, Some("text"));
    stack.add_named(&picture, Some("image"));
    stack.set_visible_child_name("empty");

    let controller = PreviewController {
        stack: stack.clone(),
        text_view,
        picture,
        tag_cache: Rc::new(RefCell::new(HashMap::new())),
        generation: Rc::new(Cell::new(0)),
    };

    (stack.upcast::<gtk::Widget>(), controller)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_text_reconstructs_the_original_content_exactly() {
        // The invariant that matters most here: concatenating every span's
        // text in order must reproduce the input byte-for-byte. A bug that
        // drops or duplicates a span would silently truncate/corrupt what
        // the user sees in the preview pane, with no error to surface it.
        let content = "fn main() {\n    println!(\"hello\");\n}\n";
        let spans = highlight_text(Path::new("test.rs"), content);
        assert!(!spans.is_empty());
        let reconstructed: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(reconstructed, content);
    }

    #[test]
    fn highlight_text_falls_back_to_plain_text_for_unknown_extensions() {
        let content = "just some plain text\nwith two lines\n";
        let spans = highlight_text(Path::new("test.unknownext12345"), content);
        assert!(!spans.is_empty());
        let reconstructed: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(reconstructed, content);
    }

    #[test]
    fn highlight_text_handles_empty_content() {
        let spans = highlight_text(Path::new("test.rs"), "");
        assert!(spans.is_empty());
    }
}
