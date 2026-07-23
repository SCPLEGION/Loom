//! Zip archive extract/create - backs the "Extract Here" and "Compress to
//! Zip" context-menu actions. Deliberately scoped to real extraction to/from
//! real directories on disk (not virtual in-archive browsing, which would
//! need a parallel filesystem layer through `fs_model`/`app_state` - a much
//! larger feature). All work runs in `tokio::task::spawn_blocking`, same
//! layering discipline as `file_ops.rs`: no GTK/glib imports here.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Extracts every entry in `archive_path` into `dest_dir` (created if
/// missing). Skips any entry whose path would escape `dest_dir` - the `zip`
/// crate's `enclosed_name()` returns `None` for those (absolute paths,
/// `../` components), which is exactly the "zip slip" attack this guards
/// against. A skipped entry is logged, never silently written outside the
/// destination, and never aborts the rest of the extraction.
pub async fn extract_zip(archive_path: PathBuf, dest_dir: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dest_dir)?;
        let file = std::fs::File::open(&archive_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let Some(enclosed) = entry.enclosed_name() else {
                tracing::warn!(
                    "skipping unsafe archive entry (escapes destination): {:?}",
                    entry.name()
                );
                continue;
            };
            let out_path = dest_dir.join(enclosed);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path)?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out_file = std::fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_file)?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(mode))?;
            }
        }
        Ok(())
    })
    .await
    .expect("extract_zip task panicked")
}

/// Creates a zip archive at `dest_zip` containing every path in `sources`.
/// Each source is added relative to *its own* parent directory, so zipping
/// `/a/b/dir` produces entries rooted at `dir/...` rather than the absolute
/// path - matching Nautilus/Thunar/Explorer's "Compress" behavior of naming
/// entries after the selection.
pub async fn create_zip(sources: Vec<PathBuf>, dest_zip: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::create(&dest_zip)?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for src in &sources {
            let base = src.parent().unwrap_or_else(|| Path::new(""));
            add_path_to_zip(&mut writer, src, base, options)?;
        }
        writer.finish()?;
        Ok(())
    })
    .await
    .expect("create_zip task panicked")
}

fn add_path_to_zip<W: Write + std::io::Seek>(
    writer: &mut zip::ZipWriter<W>,
    path: &Path,
    base: &Path,
    options: zip::write::SimpleFileOptions,
) -> std::io::Result<()> {
    let name = path.strip_prefix(base).unwrap_or(path);
    if path.is_dir() {
        writer.add_directory_from_path(name, options)?;
        // Sorted for deterministic archive contents (stable byte-for-byte
        // output across runs on the same input), not for correctness.
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for entry in entries {
            add_path_to_zip(writer, &entry, base, options)?;
        }
    } else {
        writer.start_file_from_path(name, options)?;
        let mut f = std::fs::File::open(path)?;
        std::io::copy(&mut f, writer)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("filemanager_archive_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn create_then_extract_round_trip_preserves_file_and_dir_structure() {
        let dir = scratch_dir("round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top level").unwrap();
        std::fs::write(src_dir.join("nested/inner.txt"), b"nested content").unwrap();

        let zip_path = dir.join("out.zip");
        create_zip(vec![src_dir.clone()], zip_path.clone()).await.unwrap();
        assert!(zip_path.exists());

        let extract_dir = dir.join("extracted");
        extract_zip(zip_path, extract_dir.clone()).await.unwrap();

        let extracted_top = extract_dir.join("src/top.txt");
        let extracted_nested = extract_dir.join("src/nested/inner.txt");
        assert_eq!(std::fs::read(&extracted_top).unwrap(), b"top level");
        assert_eq!(std::fs::read(&extracted_nested).unwrap(), b"nested content");
    }

    #[tokio::test]
    async fn create_zip_of_multiple_sources_from_different_parents() {
        let dir = scratch_dir("multi_source");
        let a_dir = dir.join("a");
        let b_dir = dir.join("b");
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::create_dir_all(&b_dir).unwrap();
        std::fs::write(a_dir.join("one.txt"), b"one").unwrap();
        std::fs::write(b_dir.join("two.txt"), b"two").unwrap();

        let zip_path = dir.join("multi.zip");
        create_zip(vec![a_dir.join("one.txt"), b_dir.join("two.txt")], zip_path.clone())
            .await
            .unwrap();

        let extract_dir = dir.join("extracted");
        extract_zip(zip_path, extract_dir.clone()).await.unwrap();
        assert_eq!(std::fs::read(extract_dir.join("one.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(extract_dir.join("two.txt")).unwrap(), b"two");
    }

    #[tokio::test]
    async fn extract_creates_destination_directory_if_missing() {
        let dir = scratch_dir("missing_dest");
        let src_file = dir.join("a.txt");
        std::fs::write(&src_file, b"content").unwrap();
        let zip_path = dir.join("a.zip");
        create_zip(vec![src_file], zip_path.clone()).await.unwrap();

        let dest = dir.join("does/not/exist/yet");
        assert!(!dest.exists());
        extract_zip(zip_path, dest.clone()).await.unwrap();
        assert!(dest.join("a.txt").exists());
    }

    #[tokio::test]
    async fn extract_rejects_path_traversal_entries() {
        // Hand-crafts a zip whose only entry tries to escape the
        // destination via `../` - `enclosed_name()` must reject it, and
        // extraction must complete successfully with that entry simply
        // absent, never writing outside `dest_dir`.
        let dir = scratch_dir("zip_slip");
        let zip_path = dir.join("evil.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("../escaped.txt", options).unwrap();
            writer.write_all(b"should never land outside dest_dir").unwrap();
            writer.finish().unwrap();
        }

        let dest = dir.join("dest");
        extract_zip(zip_path, dest.clone()).await.unwrap();
        assert!(!dir.join("escaped.txt").exists(), "must never escape dest_dir");
        assert!(dest.read_dir().unwrap().next().is_none(), "unsafe entry must be skipped, not written");
    }
}
