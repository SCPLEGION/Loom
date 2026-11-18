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

// Only the first this-many bytes of a text file are highlighted/previewed -
// keeps the (CPU-bound, off-main-thread but still real) highlighting cost
// bounded regardless of what the user selects. Shared with the info line's
// "first 512 KB" note.
use crate::core::preview_info::{self, PREVIEW_MAX_TEXT_BYTES};

type Rgb = (u8, u8, u8);
type TagCache = Rc<RefCell<HashMap<Rgb, gtk::TextTag>>>;

struct SyntaxAssets {
    syntax_set: syntect::parsing::SyntaxSet,
    dark_theme: syntect::highlighting::Theme,
    light_theme: syntect::highlighting::Theme,
}

/// Built once, on first use, and reused for the app's lifetime -
/// `SyntaxSet::load_defaults_newlines()` parses several hundred bundled
/// syntax definitions and isn't cheap enough to redo per file selection.
fn syntax_assets() -> &'static SyntaxAssets {
    static ASSETS: OnceLock<SyntaxAssets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let syntax_set = syntect::parsing::SyntaxSet::load_defaults_newlines();
        let theme_set = syntect::highlighting::ThemeSet::load_defaults();
        let pick = |name: &str| {
            theme_set
                .themes
                .get(name)
                .or_else(|| theme_set.themes.values().next())
                .expect("syntect ships at least one default theme")
                .clone()
        };
        let dark_theme = pick("base16-ocean.dark");
        let light_theme = pick("InspiredGitHub");
        SyntaxAssets {
            syntax_set,
            dark_theme,
            light_theme,
        }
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
fn highlight_text(path: &Path, content: &str, dark: bool) -> Vec<PreviewSpan> {
    let assets = syntax_assets();
    let syntax = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(|ext| assets.syntax_set.find_syntax_by_extension(ext))
        .unwrap_or_else(|| assets.syntax_set.find_syntax_plain_text());
    let mut highlighter = syntect::easy::HighlightLines::new(
        syntax,
        if dark {
            &assets.dark_theme
        } else {
            &assets.light_theme
        },
    );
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

/// Flattens `spans` into the full document text plus the tag ranges to apply
/// over it, as `(color, start_char, end_char)` in document order.
///
/// This exists so the buffer can be filled with a single `set_text` followed
/// by one `apply_tag` per *coloured run*. Applying spans one at a time -
/// insert, re-fetch an iter at the old offset, re-fetch the end iter, apply -
/// was four `TextBuffer` operations per span, and a 512 KB source file has on
/// the order of 10^5 spans, all in one main-loop turn. Adjacent spans of the
/// same colour are merged, which on real source files collapses long
/// stretches of same-coloured punctuation and whitespace into single ranges.
///
/// Offsets are in **characters**, not bytes, because that is what
/// `TextBuffer::iter_at_offset` takes. The running counter is carried across
/// spans rather than recomputed from the accumulated string, which would make
/// this quadratic in file size - precisely the cost being removed.
fn flatten_spans(spans: Vec<PreviewSpan>) -> (String, Vec<(Rgb, i32, i32)>) {
    let mut text = String::new();
    let mut ranges: Vec<(Rgb, i32, i32)> = Vec::new();
    let mut char_offset: i32 = 0;

    for span in spans {
        let start = char_offset;
        text.push_str(&span.text);
        char_offset += span.text.chars().count() as i32;
        let end = char_offset;
        if start == end {
            continue;
        }
        match ranges.last_mut() {
            Some((color, _, last_end)) if *color == span.color && *last_end == start => {
                *last_end = end;
            }
            _ => ranges.push((span.color, start, end)),
        }
    }

    (text, ranges)
}

pub struct PreviewController {
    stack: gtk::Stack,
    text_view: gtk::TextView,
    picture: gtk::Picture,
    // Compact metadata line under the preview ("1920 x 1080 . PNG . 2.3 MB").
    info_label: gtk::Label,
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
            self.set_info("");
            return;
        };
        if path.is_dir() {
            self.stack.set_visible_child_name("empty");
            self.set_info("Counting\u{2026}");
            // One cheap read_dir, but still a syscall per entry on a slow or
            // network mount - never on the main thread.
            let (sender, receiver) = async_channel::unbounded::<Option<usize>>();
            crate::core::runtime::RUNTIME.spawn(async move {
                let count = tokio::task::spawn_blocking(move || {
                    std::fs::read_dir(&path).ok().map(|rd| rd.count())
                })
                .await
                .ok()
                .flatten();
                let _ = sender.send(count).await;
            });
            let info_label = self.info_label.clone();
            let generation = self.generation.clone();
            glib::MainContext::default().spawn_local(async move {
                let Ok(count) = receiver.recv().await else {
                    return;
                };
                if generation.get() != my_generation {
                    return;
                }
                set_info_label(
                    &info_label,
                    &count.map(preview_info::folder_summary).unwrap_or_default(),
                );
            });
            return;
        }

        let metadata = std::fs::metadata(&path).ok();
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (content_type, _uncertain) = gio::content_type_guess(Some(&name), None::<&[u8]>);
        let mime = gio::content_type_get_mime_type(&content_type);
        let is_image = mime.as_deref().is_some_and(|m| m.starts_with("image/"));
        let is_text = mime.as_deref().is_some_and(|m| m.starts_with("text/"));
        let other_info =
            preview_info::other_summary(mime.as_deref().unwrap_or(content_type.as_str()), size);

        // A FIFO/device named like an image or text file must never be
        // read: `Texture::from_filename` would block the main thread on a
        // FIFO until a writer appears.
        if metadata.is_some_and(|m| !m.is_file()) {
            self.stack.set_visible_child_name("empty");
            self.set_info(&other_info);
            return;
        }

        if is_image {
            match gtk::gdk::Texture::from_filename(&path) {
                Ok(texture) => {
                    self.picture.set_paintable(Some(&texture));
                    self.stack.set_visible_child_name("image");
                    // `file_info` reads only the header, so it is fine on the
                    // main thread; fall back to the already-decoded texture.
                    let (format, width, height) = match gtk::gdk_pixbuf::Pixbuf::file_info(&path) {
                        Some((format, w, h)) => (format.name().map(|n| n.to_string()), w, h),
                        None => (None, texture.width(), texture.height()),
                    };
                    let format = format.unwrap_or_else(|| {
                        path.extension()
                            .map(|e| e.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    });
                    self.set_info(&preview_info::image_summary(width, height, &format, size));
                }
                Err(_) => {
                    self.stack.set_visible_child_name("empty");
                    self.set_info(&other_info);
                }
            }
            return;
        }

        if !is_text || size == 0 {
            self.stack.set_visible_child_name("empty");
            self.set_info(&other_info);
            return;
        }
        self.set_info("");

        let truncated = size > PREVIEW_MAX_TEXT_BYTES;
        // Read on the main thread (StyleManager isn't thread-safe), then moved into the worker.
        let dark = libadwaita::StyleManager::default().is_dark();
        let (sender, receiver) = async_channel::unbounded::<Option<(Vec<PreviewSpan>, String)>>();
        let path_for_task = path.clone();
        crate::core::runtime::RUNTIME.spawn(async move {
            let result = read_head(&path_for_task, PREVIEW_MAX_TEXT_BYTES)
                .await
                .map(|bytes| {
                    let info = preview_info::text_summary(&bytes, truncated, size);
                    let content = String::from_utf8_lossy(&bytes).into_owned();
                    (highlight_text(&path_for_task, &content, dark), info)
                });
            let _ = sender.send(result).await;
        });

        let text_view = self.text_view.clone();
        let stack = self.stack.clone();
        let tag_cache = self.tag_cache.clone();
        let generation = self.generation.clone();
        let info_label = self.info_label.clone();
        glib::MainContext::default().spawn_local(async move {
            let Ok(result) = receiver.recv().await else {
                return;
            };
            // A newer `show()` call has since superseded this request -
            // discard the stale result instead of overwriting a
            // newer/correct preview with an outdated one.
            if generation.get() != my_generation {
                return;
            }
            let Some((spans, info)) = result else {
                stack.set_visible_child_name("empty");
                set_info_label(&info_label, &other_info);
                return;
            };
            set_info_label(&info_label, &info);

            let (text, ranges) = flatten_spans(spans);
            let buffer = text_view.buffer();
            buffer.set_text(&text);
            for (color, start, end) in ranges {
                let tag = {
                    let mut cache = tag_cache.borrow_mut();
                    cache
                        .entry(color)
                        .or_insert_with(|| {
                            let rgba = gtk::gdk::RGBA::new(
                                color.0 as f32 / 255.0,
                                color.1 as f32 / 255.0,
                                color.2 as f32 / 255.0,
                                1.0,
                            );
                            let tag = gtk::TextTag::builder().foreground_rgba(&rgba).build();
                            buffer.tag_table().add(&tag);
                            tag
                        })
                        .clone()
                };
                buffer.apply_tag(
                    &tag,
                    &buffer.iter_at_offset(start),
                    &buffer.iter_at_offset(end),
                );
            }
            stack.set_visible_child_name("text");
        });
    }

    fn set_info(&self, text: &str) {
        set_info_label(&self.info_label, text);
    }
}

/// An empty string hides the line so "no preview" doesn't leave a blank strip.
fn set_info_label(label: &gtk::Label, text: &str) {
    label.set_label(text);
    label.set_visible(!text.is_empty());
}

/// Reads at most `max` bytes from the start of `path`, which must be a
/// regular file (see `file_ops::open_regular`: the file may have been
/// replaced by a FIFO since `show()` checked it).
async fn read_head(path: &Path, max: u64) -> Option<Vec<u8>> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let file = crate::core::file_ops::open_regular(&path).ok()?;
        let mut buf = Vec::new();
        file.take(max).read_to_end(&mut buf).ok()?;
        Some(buf)
    })
    .await
    .ok()
    .flatten()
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

    let info_label = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(6)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(vec!["dim-label".to_string(), "caption".to_string()])
        .visible(false)
        .build();

    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    stack.set_vexpand(true);
    container.append(&stack);
    container.append(&info_label);

    let controller = PreviewController {
        stack: stack.clone(),
        text_view,
        picture,
        info_label,
        tag_cache: Rc::new(RefCell::new(HashMap::new())),
        generation: Rc::new(Cell::new(0)),
    };

    (container.upcast::<gtk::Widget>(), controller)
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
        let spans = highlight_text(Path::new("test.rs"), content, true);
        assert!(!spans.is_empty());
        let reconstructed: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(reconstructed, content);
    }

    #[test]
    fn highlight_text_falls_back_to_plain_text_for_unknown_extensions() {
        let content = "just some plain text\nwith two lines\n";
        let spans = highlight_text(Path::new("test.unknownext12345"), content, true);
        assert!(!spans.is_empty());
        let reconstructed: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(reconstructed, content);
    }

    #[test]
    fn highlight_text_handles_empty_content() {
        let spans = highlight_text(Path::new("test.rs"), "", true);
        assert!(spans.is_empty());
    }

    fn span(text: &str, color: Rgb) -> PreviewSpan {
        PreviewSpan {
            text: text.to_string(),
            color,
        }
    }

    #[test]
    fn flatten_spans_merges_adjacent_runs_of_the_same_color() {
        let (text, ranges) = flatten_spans(vec![
            span("let ", (1, 1, 1)),
            span("x", (1, 1, 1)),
            span(" = ", (2, 2, 2)),
            span("1", (1, 1, 1)),
        ]);

        assert_eq!(text, "let x = 1");
        assert_eq!(
            ranges,
            vec![((1, 1, 1), 0, 5), ((2, 2, 2), 5, 8), ((1, 1, 1), 8, 9)],
            "same-colored neighbours must collapse into one range, \
             but a color change must break the run"
        );
    }

    #[test]
    fn flatten_spans_offsets_are_in_characters_not_bytes() {
        // `TextBuffer::iter_at_offset` counts characters; using byte offsets
        // would land mid-codepoint and colour the wrong text on any file
        // containing non-ASCII.
        let (text, ranges) = flatten_spans(vec![
            span("\u{00e9}\u{00e9}", (1, 1, 1)),
            span("ab", (2, 2, 2)),
        ]);

        assert_eq!(text, "\u{00e9}\u{00e9}ab");
        assert_eq!(ranges, vec![((1, 1, 1), 0, 2), ((2, 2, 2), 2, 4)]);
    }

    #[test]
    fn flatten_spans_skips_empty_spans_and_handles_no_spans() {
        let (text, ranges) = flatten_spans(vec![span("", (1, 1, 1)), span("a", (2, 2, 2))]);
        assert_eq!(text, "a");
        assert_eq!(ranges, vec![((2, 2, 2), 0, 1)]);

        let (text, ranges) = flatten_spans(Vec::new());
        assert!(text.is_empty());
        assert!(ranges.is_empty());
    }

    /// The invariant that matters for the whole rewrite: the ranges must
    /// tile the document exactly, with no gap and no overlap, or the preview
    /// silently renders some text uncoloured or double-tagged.
    #[test]
    fn flatten_spans_ranges_tile_the_text_without_gaps_or_overlap() {
        let content = "fn main() {\n    println!(\"hello\");\n}\n";
        let (text, ranges) = flatten_spans(highlight_text(Path::new("test.rs"), content, true));

        assert_eq!(text, content);
        let mut expected_start = 0;
        for (_, start, end) in &ranges {
            assert_eq!(*start, expected_start);
            assert!(end > start);
            expected_start = *end;
        }
        assert_eq!(expected_start as usize, text.chars().count());
    }
}
