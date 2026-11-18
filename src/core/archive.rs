//! Archive extract/create - backs the "Extract Here" and "Compress" (submenu:
//! "To Zip"/"To tar.gz") context-menu actions. "Extract Here" reads `.zip`,
//! `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz`/`.tbz2`, `.7z`, and `.rar` -
//! `ui::window`/`core::app_state` dispatch to the right function here by
//! extension. Deliberately scoped to real
//! extraction to/from real directories on disk (not virtual in-archive
//! browsing, which would need a parallel filesystem layer through
//! `fs_model`/`app_state` - a much larger feature). All work runs in
//! `tokio::task::spawn_blocking`, same layering discipline as
//! `file_ops.rs`: no GTK/glib imports here.
//!
//! Password support: `.zip` (AES-256 and legacy ZipCrypto) and `.7z`
//! (AES-256) can be both read and written with a password; `.rar` extraction
//! can supply a password to `unrar` but this app never creates `.rar` files
//! (see `extract_rar`'s doc comment). `.tar`/`.tar.gz`/`.tar.bz2` have no
//! native encryption format, so they never take a password. Every
//! `extract_*` function returns an [`ExtractOutcome`] rather than failing
//! outright when a password is missing or wrong, so `AppState::
//! extract_selected_archive` can prompt and retry instead of just reporting
//! an error.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Result of an extraction attempt against a possibly password-protected
/// archive. Kept distinct from an `Err` so a missing/wrong password is a
/// normal, retryable outcome rather than a hard failure - the caller
/// (`AppState::extract_selected_archive`) matches on this to decide whether
/// to prompt for a password and try again, versus showing an error toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractOutcome {
    /// Extraction completed.
    Done,
    /// The archive has at least one encrypted entry and no password was
    /// supplied.
    PasswordRequired,
    /// A password was supplied but didn't decrypt the archive.
    WrongPassword,
}

// Zip-bomb guards: a zip's central directory declares each entry's
// uncompressed size, but that declaration isn't trustworthy on its own (a
// crafted deflate stream can decompress to more than it claims) - so this
// checks the declared size up front (cheap, catches the obvious case) AND
// caps actual bytes written per entry via a `Read::take` wrapper (catches a
// dishonest declaration), plus a running total across the whole archive so
// many moderately-sized entries can't collectively exhaust disk either.
// Generous relative to legitimate use (most archives are far smaller) while
// still bounding worst-case damage from a malicious or corrupt file.
const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Extracts every entry in `archive_path` into `dest_dir` (created if
/// missing). Skips any entry whose path would escape `dest_dir` - the `zip`
/// crate's `enclosed_name()` returns `None` for those (absolute paths,
/// `../` components), which is exactly the "zip slip" attack this guards
/// against. A skipped entry is logged, never silently written outside the
/// destination, and never aborts the rest of the extraction. Also guards
/// against zip bombs - see `MAX_ENTRY_BYTES`/`MAX_TOTAL_BYTES` above; an
/// oversized entry is skipped (with its partial output removed) rather
/// than aborting the whole extraction, but the running total exceeding
/// `MAX_TOTAL_BYTES` does abort (returns an error) since at that point
/// continuing is itself the disk-exhaustion risk this guards against.
///
/// `password` is tried against every entry; if an entry turns out to be
/// encrypted and `password` is `None`, extraction stops immediately and
/// returns `Ok(ExtractOutcome::PasswordRequired)` (nothing written for that
/// entry or any entry after it - already-extracted earlier entries are left
/// in place, same "no whole-archive rollback" posture as the size-limit
/// abort path below). A supplied-but-wrong password stops the same way with
/// `Ok(ExtractOutcome::WrongPassword)`.
pub async fn extract_zip(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    password: Option<String>,
) -> std::io::Result<ExtractOutcome> {
    extract_zip_with_limits(
        archive_path,
        dest_dir,
        password,
        MAX_ENTRY_BYTES,
        MAX_TOTAL_BYTES,
    )
    .await
}

async fn extract_zip_with_limits(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    password: Option<String>,
    max_entry_bytes: u64,
    max_total_bytes: u64,
) -> std::io::Result<ExtractOutcome> {
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dest_dir)?;
        let file = std::fs::File::open(&archive_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        let mut total_bytes: u64 = 0;
        let mut skipped_existing: usize = 0;
        for i in 0..archive.len() {
            let entry_result = match &password {
                Some(pw) => archive.by_index_decrypt(i, pw.as_bytes()),
                None => archive.by_index(i),
            };
            let mut entry = match entry_result {
                Ok(entry) => entry,
                Err(zip::result::ZipError::UnsupportedArchive(msg))
                    if msg == zip::result::ZipError::PASSWORD_REQUIRED =>
                {
                    return Ok(ExtractOutcome::PasswordRequired);
                }
                Err(zip::result::ZipError::InvalidPassword) => {
                    return Ok(ExtractOutcome::WrongPassword);
                }
                Err(e) => return Err(e.into()),
            };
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
            if entry.size() > max_entry_bytes {
                tracing::warn!(
                    "skipping oversized archive entry ({} bytes claimed, limit {}): {:?}",
                    entry.size(),
                    max_entry_bytes,
                    entry.name()
                );
                continue;
            }
            if total_bytes.saturating_add(entry.size()) > max_total_bytes {
                return Err(std::io::Error::other(format!(
                    "archive extraction aborted: total size exceeds the {max_total_bytes}-byte limit"
                )));
            }
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // `create_new` (O_EXCL): never truncates an existing file and never
            // follows a pre-existing symlink at the target.
            let mut out_file = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out_path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    skipped_existing += 1;
                    tracing::warn!(
                        "not overwriting existing destination file: {:?}",
                        out_path
                    );
                    continue;
                }
                Err(e) => return Err(e),
            };
            // `take(max_entry_bytes + 1)`, not `max_entry_bytes`, so
            // `copied > max_entry_bytes` unambiguously means the actual
            // decompressed stream exceeded the limit (as opposed to
            // landing exactly on it).
            let copied = std::io::copy(&mut (&mut entry).take(max_entry_bytes + 1), &mut out_file)?;
            if copied > max_entry_bytes {
                drop(out_file);
                let _ = std::fs::remove_file(&out_path);
                tracing::warn!(
                    "archive entry decompressed past its declared size limit, removed partial output: {:?}",
                    entry.name()
                );
                continue;
            }
            total_bytes += copied;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(mode & 0o777))?;
            }
        }
        if skipped_existing > 0 {
            tracing::warn!(
                "{skipped_existing} archive entries skipped because the destination file already exists"
            );
        }
        Ok(ExtractOutcome::Done)
    })
    .await
    .expect("extract_zip task panicked")
}

/// Which outer compression layer wraps a `.tar` stream, if any - `tar`
/// itself is always the same underlying format either way, only the
/// decoder feeding it changes. Mirrors the extension-detection in
/// `app_state::archive_dest_and_kind` (`ArchiveKind::Tar`/`TarGz`/`TarBz2`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TarCompression {
    Plain,
    Gzip,
    Bzip2,
}

/// Extracts a `.tar`, `.tar.gz`/`.tgz`, or `.tar.bz2`/`.tbz`/`.tbz2` archive
/// into `dest_dir` (created if missing). The `tar` crate protects against
/// path traversal on its own (`Entry::unpack_in` - the documented safe
/// entry point, not the lower-level `unpack` - rejects `..` components and
/// validates symlink targets; see the crate's top-level "Security" docs),
/// but has no notion of a size cap, so the same `MAX_ENTRY_BYTES`/
/// `MAX_TOTAL_BYTES` guards as `extract_zip` apply here too - an oversized
/// entry is skipped (never unpacked in the first place, so nothing partial
/// to clean up) without aborting the rest of the archive; exceeding the
/// running total aborts with an error, same reasoning as the zip case.
pub async fn extract_tar(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    compression: TarCompression,
) -> std::io::Result<()> {
    extract_tar_with_limits(
        archive_path,
        dest_dir,
        compression,
        MAX_ENTRY_BYTES,
        MAX_TOTAL_BYTES,
    )
    .await
}

async fn extract_tar_with_limits(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    compression: TarCompression,
    max_entry_bytes: u64,
    max_total_bytes: u64,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dest_dir)?;
        let file = std::fs::File::open(&archive_path)?;
        let mut total_bytes: u64 = 0;

        // `Archive<R>` is generic over the reader; gzip/bzip2 wrap the file
        // in a decoder first, a plain .tar reads the file directly - boxed
        // as `dyn Read` so all three branches produce the same concrete
        // type below.
        let reader: Box<dyn Read> = match compression {
            TarCompression::Plain => Box::new(file),
            TarCompression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(file)),
            TarCompression::Bzip2 => Box::new(bzip2::read::BzDecoder::new(file)),
        };
        let mut archive = tar::Archive::new(reader);
        archive.set_overwrite(false);
        let mut skipped_existing: usize = 0;
        // Paths this extraction already wrote: a later entry for the same
        // path (appended tars) overwrites them, pre-existing files stay.
        let mut written: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();

        for entry in archive.entries()? {
            let mut entry = entry?;
            let size = entry.size();
            let name = entry
                .path()
                .map(|p| p.display().to_string())
                .unwrap_or_default();

            if size > max_entry_bytes {
                tracing::warn!(
                    "skipping oversized archive entry ({size} bytes claimed, limit {max_entry_bytes}): {name:?}"
                );
                // Deliberately does NOT call unpack/unpack_in - dropping
                // this `Entry` without reading it is how the `tar` crate
                // expects callers to skip an entry; the next iterator step
                // still lands on the correct following header.
                continue;
            }
            if total_bytes.saturating_add(size) > max_total_bytes {
                return Err(std::io::Error::other(format!(
                    "archive extraction aborted: total size exceeds the {max_total_bytes}-byte limit"
                )));
            }

            // Never replace anything already in the destination (the
            // destination folder may be a reused sibling). lstat, so an
            // existing symlink counts as existing and is never followed.
            if !entry.header().entry_type().is_dir()
                && let Ok(rel) = entry.path()
            {
                let plain = rel.components().all(|c| {
                    matches!(
                        c,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                });
                let target = dest_dir.join(&*rel);
                if plain
                    && !written.contains(&target)
                    && std::fs::symlink_metadata(&target).is_ok()
                {
                    skipped_existing += 1;
                    tracing::warn!("not overwriting existing destination file: {name:?}");
                    continue;
                }
                if plain {
                    if written.contains(&target) {
                        // Later version of an entry we wrote ourselves.
                        let _ = std::fs::remove_file(&target);
                    }
                    written.insert(target);
                }
            }

            match entry.unpack_in(&dest_dir) {
                Ok(true) => total_bytes += size,
                Ok(false) => {
                    tracing::warn!("skipping unsafe archive entry (escapes destination): {name:?}");
                }
                Err(e) => return Err(e),
            }
        }
        if skipped_existing > 0 {
            tracing::warn!(
                "{skipped_existing} archive entries skipped because the destination file already exists"
            );
        }
        Ok(())
    })
    .await
    .expect("extract_tar task panicked")
}

/// Extracts a `.7z` archive into `dest_dir` (created if missing). Like
/// `tar`, `sevenz_rust2` has its own built-in path-traversal protection -
/// `decompress_with_extract_fn`'s `safe_join` rejects `..`/absolute/drive-
/// prefixed entry names before this function's callback ever sees them -
/// but no size cap of its own, so the same `MAX_ENTRY_BYTES`/
/// `MAX_TOTAL_BYTES` guards as `extract_zip`/`extract_tar` apply here too.
/// Returns `std::io::Result` like its siblings even though the underlying
/// crate uses its own `sevenz_rust2::Error` type, so callers (see
/// `AppState::extract_selected_archive`) can treat all three archive kinds
/// identically. See `extract_zip`'s doc comment for the `password`/
/// `ExtractOutcome` contract - identical here, backed by `sevenz_rust2`'s own
/// `Error::PasswordRequired`/`Error::MaybeBadPassword` instead of hand-rolled
/// detection.
pub async fn extract_7z(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    password: Option<String>,
) -> std::io::Result<ExtractOutcome> {
    extract_7z_with_limits(
        archive_path,
        dest_dir,
        password,
        MAX_ENTRY_BYTES,
        MAX_TOTAL_BYTES,
    )
    .await
}

async fn extract_7z_with_limits(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    password: Option<String>,
    max_entry_bytes: u64,
    max_total_bytes: u64,
) -> std::io::Result<ExtractOutcome> {
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&archive_path)?;
        let password = password
            .as_deref()
            .map(sevenz_rust2::Password::new)
            .unwrap_or_else(sevenz_rust2::Password::empty);
        let mut total_bytes: u64 = 0;
        let result = sevenz_rust2::decompress_with_extract_fn_and_password(
            file,
            &dest_dir,
            password,
            move |entry, reader, dest_path| {
                if !entry.is_directory() && entry.size() > max_entry_bytes {
                    tracing::warn!(
                        "skipping oversized archive entry ({} bytes claimed, limit {max_entry_bytes}): {:?}",
                        entry.size(),
                        entry.name()
                    );
                    // `false` tells the crate this entry was deliberately
                    // not extracted (not an error) - same semantics as
                    // `tar::Entry::unpack_in`'s `Ok(false)`.
                    return Ok(false);
                }
                if total_bytes.saturating_add(entry.size()) > max_total_bytes {
                    return Err(sevenz_rust2::Error::Io(
                        std::io::Error::other(format!(
                            "archive extraction aborted: total size exceeds the {max_total_bytes}-byte limit"
                        )),
                        std::borrow::Cow::Borrowed("size limit"),
                    ));
                }
                if !entry.is_directory() && std::fs::symlink_metadata(dest_path).is_ok() {
                    tracing::warn!(
                        "not overwriting existing destination file: {:?}",
                        dest_path
                    );
                    return Ok(false);
                }
                let unpacked = sevenz_rust2::default_entry_extract_fn(entry, reader, dest_path)?;
                if unpacked {
                    total_bytes += entry.size();
                }
                Ok(unpacked)
            },
        );
        match result {
            Ok(()) => Ok(ExtractOutcome::Done),
            Err(sevenz_rust2::Error::PasswordRequired) => Ok(ExtractOutcome::PasswordRequired),
            Err(sevenz_rust2::Error::MaybeBadPassword(_)) => Ok(ExtractOutcome::WrongPassword),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    })
    .await
    .expect("extract_7z task panicked")
}

/// Extracts a `.rar` archive into `dest_dir` (created if missing) by
/// shelling out to the system's `unrar` tool, rather than a Rust decoder
/// like the other three formats here. RAR is a proprietary, patent-
/// encumbered format - there is no maintained pure-Rust (or even freely
/// licensed C) decoder to vendor, and the official `unrar` tool is
/// itself only "freeware", not open source, so it can't be bundled either.
/// Shelling out to whatever `unrar` the user already has installed is the
/// same approach Nautilus/Thunar's own RAR support ultimately reduces to
/// (via file-roller/xarchiver, which do the same thing one layer up).
///
/// This means the `MAX_ENTRY_BYTES`/`MAX_TOTAL_BYTES` decompression-bomb
/// guards the other three formats enforce do NOT apply here - `unrar`
/// controls its own extraction with no per-entry hook this code can
/// intercept. Documented, not silent (see `docs/comparison.md`).
///
/// `password` is passed via `-p<password>`; with no password this passes
/// `-p-` instead (explicitly "don't prompt for one" - `unrar`'s stdin isn't
/// a terminal here, so an interactive prompt would just hang otherwise).
/// `unrar` documents exit code 11 (`RARX_BADPWD`) as its single signal for
/// "password missing or wrong" - it doesn't distinguish the two itself, so
/// this maps that exit code to `PasswordRequired` when `password` was
/// `None` and `WrongPassword` when one was supplied but rejected.
pub async fn extract_rar(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    password: Option<String>,
) -> std::io::Result<ExtractOutcome> {
    tokio::fs::create_dir_all(&dest_dir).await?;

    // Trailing slash matters to unrar: it's how the CLI distinguishes "this
    // argument is the destination directory" from "this is another file to
    // extract".
    let mut dest_arg = dest_dir.into_os_string();
    dest_arg.push("/");

    const RARX_BADPWD: i32 = 11;

    // A relative archive path starting with '-' would be parsed as a switch:
    // make it absolute (and also pass `--` below).
    let archive_arg = if archive_path.is_absolute() {
        archive_path.clone()
    } else {
        tokio::fs::canonicalize(&archive_path).await?
    };

    let output = tokio::process::Command::new("unrar")
        // x = extract with full paths (not `e`, which flattens everything
        // into one directory - matches this app's other extract_* keeping
        // the archive's internal directory structure).
        .arg("x")
        .arg("-o-") // never overwrite existing files
        .arg("-y") // assume yes on any other prompt (e.g. a corrupt-header warning)
        // NOTE: the password is visible in the process argv (`ps`) while
        // unrar runs; unrar offers no non-interactive alternative.
        .arg(match &password {
            Some(pw) => format!("-p{pw}"),
            None => "-p-".to_string(),
        })
        .arg("--")
        .arg(&archive_arg)
        .arg(&dest_arg)
        .output()
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "RAR extraction requires the 'unrar' tool to be installed",
                )
            } else {
                e
            }
        })?;

    if output.status.success() {
        Ok(ExtractOutcome::Done)
    } else if output.status.code() == Some(RARX_BADPWD) {
        Ok(if password.is_some() {
            ExtractOutcome::WrongPassword
        } else {
            ExtractOutcome::PasswordRequired
        })
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        // unrar sometimes puts the actually-useful error line on stdout,
        // not stderr - include both rather than guessing which one has it.
        Err(std::io::Error::other(format!(
            "unrar exited with {}: {}",
            output.status,
            if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            }
        )))
    }
}

/// Runs `build` against a temp file next to `dest`, then moves it into place
/// only on success (temp removed on error). Never replaces an existing
/// `dest`: if it exists at the end, returns `AlreadyExists`.
fn with_temp_dest<F>(dest: &Path, build: F) -> std::io::Result<()>
where
    F: FnOnce(&Path) -> std::io::Result<()>,
{
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    // Fixed-length name: embedding the original name could exceed NAME_MAX.
    let tmp = dest.with_file_name(format!(
        ".loom-tmp-{}-{}.part",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = build(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // hard_link fails if `dest` exists, giving an atomic no-clobber publish.
    match std::fs::hard_link(&tmp, dest) {
        Ok(()) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
        Err(_) => {
            // Filesystem without hard links: fall back to check + rename.
            if std::fs::symlink_metadata(dest).is_ok() {
                let _ = std::fs::remove_file(&tmp);
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "destination archive already exists",
                ))
            } else {
                std::fs::rename(&tmp, dest).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })
            }
        }
    }
}

/// Creates a zip archive at `dest_zip` containing every path in `sources`.
/// Each source is added relative to *its own* parent directory, so zipping
/// `/a/b/dir` produces entries rooted at `dir/...` rather than the absolute
/// path - matching Nautilus/Thunar/Explorer's "Compress" behavior of naming
/// entries after the selection. `password` encrypts every entry with
/// AES-256 (the modern, non-broken zip encryption - `extract_zip` still
/// reads legacy ZipCrypto too, for archives made elsewhere, but this app
/// only ever writes AES-256) when `Some`; `None` writes a plain archive
/// exactly as before.
pub async fn create_zip(
    sources: Vec<PathBuf>,
    dest_zip: PathBuf,
    password: Option<String>,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        with_temp_dest(&dest_zip, |tmp| {
            let file = std::fs::File::create(tmp)?;
            let mut writer = zip::ZipWriter::new(file);
            let mut options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            if let Some(pw) = &password {
                options = options.with_aes_encryption(zip::AesMode::Aes256, pw);
            }
            for src in &sources {
                let base = src.parent().unwrap_or_else(|| Path::new(""));
                add_path_to_zip(&mut writer, src, base, options)?;
            }
            writer.finish()?;
            Ok(())
        })
    })
    .await
    .expect("create_zip task panicked")
}

fn add_path_to_zip<W: Write + std::io::Seek>(
    writer: &mut zip::ZipWriter<W>,
    path: &Path,
    base: &Path,
    // Not `SimpleFileOptions` (= `FileOptions<'static, ()>`): `with_aes_encryption`
    // ties its returned `FileOptions`'s lifetime to the borrowed password, so a
    // password-bearing `options` value can't be `'static`.
    options: zip::write::FileOptions<'_, ()>,
) -> std::io::Result<()> {
    let name = path.strip_prefix(base).unwrap_or(path);
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        // Stored as a symlink entry, never followed (avoids `loop -> ..`).
        let target = std::fs::read_link(path)?;
        writer.add_symlink_from_path(name, target, options)?;
    } else if meta.is_dir() {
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
    } else if !meta.is_file() {
        // FIFO/socket/device: no content to store, and opening a FIFO
        // would block until a writer appears.
        tracing::warn!("skipping special file (not stored in .zip): {:?}", path);
    } else {
        let options = options.large_file(meta.len() >= 0xFFFF_FFFF);
        writer.start_file_from_path(name, options)?;
        let mut f = crate::core::file_ops::open_regular(path)?;
        std::io::copy(&mut f, writer)?;
    }
    Ok(())
}

/// Creates a `.tar.gz` archive at `dest_targz` containing every path in
/// `sources`, gzip-compressed. Same "each source relative to its own
/// parent" naming convention as `create_zip`.
pub async fn create_tar_gz(sources: Vec<PathBuf>, dest_targz: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        with_temp_dest(&dest_targz, |tmp| {
            let file = std::fs::File::create(tmp)?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);
            builder.follow_symlinks(false);
            for src in &sources {
                let base = src.parent().unwrap_or_else(|| Path::new(""));
                add_path_to_tar(&mut builder, src, base)?;
            }
            builder.into_inner()?.finish()?;
            Ok(())
        })
    })
    .await
    .expect("create_tar_gz task panicked")
}

fn add_path_to_tar<W: Write>(
    builder: &mut tar::Builder<W>,
    path: &Path,
    base: &Path,
) -> std::io::Result<()> {
    let name = path.strip_prefix(base).unwrap_or(path);
    // `append_path_with_name` only adds a single entry for a directory (no
    // recursion - see the `tar` crate's own doc note on that function), so
    // this walks children manually, same shape as `add_path_to_zip` above
    // including the same "sorted for deterministic output" reasoning.
    builder.append_path_with_name(path, name)?;
    if std::fs::symlink_metadata(path)?.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for entry in entries {
            add_path_to_tar(builder, &entry, base)?;
        }
    }
    Ok(())
}

/// Creates a `.7z` archive at `dest_7z` containing every path in `sources`.
/// Same "each source relative to its own parent" naming convention as
/// `create_zip`/`create_tar_gz`, and the same manual recursive walk those
/// two use - `sevenz_rust2::ArchiveWriter::push_archive_entry` adds exactly
/// one entry per call, no built-in "add this whole directory tree" helper
/// (unlike `sevenz_rust2::compress_to_path`, which only takes a single
/// source directory and can't combine an arbitrary multi-source selection
/// the way this function needs to). `password`, when `Some`, AES-256-
/// encrypts the content stream - same content-methods chain (AES then
/// LZMA2) `sevenz_rust2`'s own `compress_to_path_with_password` convenience
/// function uses internally.
pub async fn create_7z(
    sources: Vec<PathBuf>,
    dest_7z: PathBuf,
    password: Option<String>,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        with_temp_dest(&dest_7z, |tmp| {
            let mut writer = sevenz_rust2::ArchiveWriter::create(tmp)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            if let Some(pw) = &password {
                writer.set_content_methods(vec![
                    sevenz_rust2::encoder_options::AesEncoderOptions::new(
                        sevenz_rust2::Password::new(pw),
                    )
                    .into(),
                    sevenz_rust2::EncoderMethod::LZMA2.into(),
                ]);
            }
            for src in &sources {
                let base = src.parent().unwrap_or_else(|| Path::new(""));
                add_path_to_7z(&mut writer, src, base)?;
            }
            writer.finish()?;
            Ok(())
        })
    })
    .await
    .expect("create_7z task panicked")
}

fn add_path_to_7z<W: Write + std::io::Seek>(
    writer: &mut sevenz_rust2::ArchiveWriter<W>,
    path: &Path,
    base: &Path,
) -> std::io::Result<()> {
    let name = path
        .strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned();
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        tracing::warn!(
            "skipping symlink (not supported in .7z creation): {:?}",
            path
        );
        return Ok(());
    }
    if !meta.is_dir() && !meta.is_file() {
        tracing::warn!("skipping special file (not stored in .7z): {:?}", path);
        return Ok(());
    }
    let entry = sevenz_rust2::ArchiveEntry::from_path(path, name);
    if meta.is_dir() {
        writer
            .push_archive_entry::<std::fs::File>(entry, None)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        // Sorted for deterministic archive contents, same reasoning as
        // `add_path_to_zip`/`add_path_to_tar` above.
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for entry_path in entries {
            add_path_to_7z(writer, &entry_path, base)?;
        }
    } else {
        let file = crate::core::file_ops::open_regular(path)?;
        writer
            .push_archive_entry(entry, Some(file))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("loom_archive_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_zip_terminates_on_symlink_loop_and_stores_symlink() {
        let dir = scratch_dir("zip_loop");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::os::unix::fs::symlink("..", src.join("loop")).unwrap();
        let zip_path = dir.join("out.zip");
        create_zip(vec![src.clone()], zip_path.clone(), None)
            .await
            .unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        let names: Vec<String> = (0..z.len())
            .map(|i| z.by_index(i).unwrap().name().to_string())
            .collect();
        assert!(names.iter().any(|n| n == "src/loop"), "{names:?}");
        assert!(names.iter().any(|n| n == "src/a.txt"));
    }

    #[tokio::test]
    async fn create_zip_refuses_existing_dest_and_leaves_it_intact() {
        let dir = scratch_dir("zip_exists");
        let src = dir.join("f.txt");
        std::fs::write(&src, b"x").unwrap();
        let dest = dir.join("out.zip");
        std::fs::write(&dest, b"precious").unwrap();
        let err = create_zip(vec![src], dest.clone(), None).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"precious");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("loom-tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    fn write_simple_zip(path: &Path, name: &str, data: &[u8], mode: u32) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default().unix_permissions(mode);
        w.start_file(name, opts).unwrap();
        w.write_all(data).unwrap();
        w.finish().unwrap();
    }

    #[tokio::test]
    async fn extract_zip_does_not_overwrite_existing_file() {
        let dir = scratch_dir("zip_no_overwrite");
        let zp = dir.join("a.zip");
        write_simple_zip(&zp, "f.txt", b"new", 0o644);
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("f.txt"), b"old").unwrap();
        extract_zip(zp, out.clone(), None).await.unwrap();
        assert_eq!(std::fs::read(out.join("f.txt")).unwrap(), b"old");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn extract_zip_masks_setuid_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("zip_setuid");
        let zp = dir.join("a.zip");
        write_simple_zip(&zp, "f", b"x", 0o4755);
        let out = dir.join("out");
        extract_zip(zp, out.clone(), None).await.unwrap();
        let mode = std::fs::metadata(out.join("f"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7000, 0);
        assert_eq!(mode & 0o777, 0o755);
    }

    #[tokio::test]
    async fn extract_tar_gz_reads_multi_member_gzip() {
        let dir = scratch_dir("multi_gz");
        let mk = |name: &str, data: &[u8]| {
            let mut b = tar::Builder::new(Vec::new());
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, name, data).unwrap();
            b.into_inner().unwrap()
        };
        let mut gz_bytes = Vec::new();
        for (n, d) in [("one.txt", &b"1"[..]), ("two.txt", &b"2"[..])] {
            let mut raw = mk(n, d);
            // Strip the 1024-byte end-of-archive marker so the two members
            // concatenate into one continuous tar stream.
            raw.truncate(raw.len() - 1024);
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&raw).unwrap();
            gz_bytes.extend(e.finish().unwrap());
        }
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(&[0u8; 1024]).unwrap();
        gz_bytes.extend(e.finish().unwrap());
        let tgz = dir.join("m.tar.gz");
        std::fs::write(&tgz, gz_bytes).unwrap();
        let out = dir.join("out");
        extract_tar(tgz, out.clone(), TarCompression::Gzip)
            .await
            .unwrap();
        assert_eq!(std::fs::read(out.join("one.txt")).unwrap(), b"1");
        assert_eq!(std::fs::read(out.join("two.txt")).unwrap(), b"2");
    }

    #[tokio::test]
    async fn create_then_extract_round_trip_preserves_file_and_dir_structure() {
        let dir = scratch_dir("round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top level").unwrap();
        std::fs::write(src_dir.join("nested/inner.txt"), b"nested content").unwrap();

        let zip_path = dir.join("out.zip");
        create_zip(vec![src_dir.clone()], zip_path.clone(), None)
            .await
            .unwrap();
        assert!(zip_path.exists());

        let extract_dir = dir.join("extracted");
        extract_zip(zip_path, extract_dir.clone(), None)
            .await
            .unwrap();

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
        create_zip(
            vec![a_dir.join("one.txt"), b_dir.join("two.txt")],
            zip_path.clone(),
            None,
        )
        .await
        .unwrap();

        let extract_dir = dir.join("extracted");
        extract_zip(zip_path, extract_dir.clone(), None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(extract_dir.join("one.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(extract_dir.join("two.txt")).unwrap(), b"two");
    }

    #[tokio::test]
    async fn extract_creates_destination_directory_if_missing() {
        let dir = scratch_dir("missing_dest");
        let src_file = dir.join("a.txt");
        std::fs::write(&src_file, b"content").unwrap();
        let zip_path = dir.join("a.zip");
        create_zip(vec![src_file], zip_path.clone(), None)
            .await
            .unwrap();

        let dest = dir.join("does/not/exist/yet");
        assert!(!dest.exists());
        extract_zip(zip_path, dest.clone(), None).await.unwrap();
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
            writer
                .write_all(b"should never land outside dest_dir")
                .unwrap();
            writer.finish().unwrap();
        }

        let dest = dir.join("dest");
        extract_zip(zip_path, dest.clone(), None).await.unwrap();
        assert!(
            !dir.join("escaped.txt").exists(),
            "must never escape dest_dir"
        );
        assert!(
            dest.read_dir().unwrap().next().is_none(),
            "unsafe entry must be skipped, not written"
        );
    }

    #[tokio::test]
    async fn oversized_entry_is_skipped_not_written_and_siblings_still_extract() {
        // A real entry whose *declared* uncompressed size exceeds a
        // (deliberately tiny, test-only) per-entry limit. Its sibling must
        // still extract normally - one oversized entry must not abort the
        // whole archive.
        let dir = scratch_dir("oversized_entry");
        let zip_path = dir.join("big.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("too_big.bin", options).unwrap();
            writer.write_all(&vec![0u8; 1000]).unwrap();
            writer.start_file("fine.txt", options).unwrap();
            writer.write_all(b"small enough").unwrap();
            writer.finish().unwrap();
        }

        let dest = dir.join("dest");
        extract_zip_with_limits(zip_path, dest.clone(), None, 100, 1_000_000)
            .await
            .unwrap();
        assert!(
            !dest.join("too_big.bin").exists(),
            "entry over the per-entry limit must be skipped"
        );
        assert_eq!(
            std::fs::read(dest.join("fine.txt")).unwrap(),
            b"small enough"
        );
    }

    #[tokio::test]
    async fn total_size_over_budget_aborts_extraction() {
        let dir = scratch_dir("total_budget");
        let zip_path = dir.join("many.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            for i in 0..5 {
                writer.start_file(format!("f{i}.bin"), options).unwrap();
                writer.write_all(&[0u8; 100]).unwrap();
            }
            writer.finish().unwrap();
        }

        let dest = dir.join("dest");
        // Each entry (100 bytes) is under the per-entry limit, but 5 of
        // them blow a 250-byte total budget - must abort with an error
        // rather than silently keep extracting past it.
        let result = extract_zip_with_limits(zip_path, dest, None, 1_000, 250).await;
        assert!(
            result.is_err(),
            "extraction must abort once the total budget is exceeded"
        );
    }

    #[tokio::test]
    async fn extract_tar_later_entry_wins_but_preexisting_files_are_kept() {
        let dir = scratch_dir("tar_appended");
        let tar_path = dir.join("app.tar");
        {
            let file = std::fs::File::create(&tar_path).unwrap();
            let mut builder = tar::Builder::new(file);
            for (name, data) in [
                ("f.txt", &b"v1"[..]),
                ("f.txt", b"v2"),
                ("keep.txt", b"new"),
            ] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                builder.append_data(&mut h, name, data).unwrap();
            }
            builder.finish().unwrap();
        }
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("keep.txt"), b"old").unwrap();
        extract_tar(tar_path, out.clone(), TarCompression::Plain)
            .await
            .unwrap();
        assert_eq!(std::fs::read(out.join("f.txt")).unwrap(), b"v2");
        assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"old");
    }

    #[tokio::test]
    async fn extract_tar_plain_round_trip_preserves_file_and_dir_structure() {
        let dir = scratch_dir("tar_round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top level").unwrap();
        std::fs::write(src_dir.join("nested/inner.txt"), b"nested content").unwrap();

        let tar_path = dir.join("out.tar");
        {
            let file = std::fs::File::create(&tar_path).unwrap();
            let mut builder = tar::Builder::new(file);
            builder.append_dir_all("src", &src_dir).unwrap();
            builder.finish().unwrap();
        }

        let extract_dir = dir.join("extracted");
        extract_tar(tar_path, extract_dir.clone(), TarCompression::Plain)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(extract_dir.join("src/top.txt")).unwrap(),
            b"top level"
        );
        assert_eq!(
            std::fs::read(extract_dir.join("src/nested/inner.txt")).unwrap(),
            b"nested content"
        );
    }

    #[tokio::test]
    async fn extract_tar_gz_round_trip_decompresses_and_extracts() {
        let dir = scratch_dir("tar_gz_round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"gzipped content").unwrap();

        let tar_gz_path = dir.join("out.tar.gz");
        {
            let file = std::fs::File::create(&tar_gz_path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);
            builder.append_dir_all("src", &src_dir).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let extract_dir = dir.join("extracted");
        extract_tar(tar_gz_path, extract_dir.clone(), TarCompression::Gzip)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(extract_dir.join("src/a.txt")).unwrap(),
            b"gzipped content"
        );
    }

    #[tokio::test]
    async fn extract_tar_bz2_round_trip_decompresses_and_extracts() {
        let dir = scratch_dir("tar_bz2_round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"bzip2 content").unwrap();

        let tar_bz2_path = dir.join("out.tar.bz2");
        {
            let file = std::fs::File::create(&tar_bz2_path).unwrap();
            let encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::default());
            let mut builder = tar::Builder::new(encoder);
            builder.append_dir_all("src", &src_dir).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let extract_dir = dir.join("extracted");
        extract_tar(tar_bz2_path, extract_dir.clone(), TarCompression::Bzip2)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(extract_dir.join("src/a.txt")).unwrap(),
            b"bzip2 content"
        );
    }

    #[tokio::test]
    async fn create_tar_gz_then_extract_round_trip_preserves_file_and_dir_structure() {
        let dir = scratch_dir("create_tar_gz_round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top level").unwrap();
        std::fs::write(src_dir.join("nested/inner.txt"), b"nested content").unwrap();

        let tar_gz_path = dir.join("out.tar.gz");
        create_tar_gz(vec![src_dir.clone()], tar_gz_path.clone())
            .await
            .unwrap();
        assert!(tar_gz_path.exists());

        let extract_dir = dir.join("extracted");
        extract_tar(tar_gz_path, extract_dir.clone(), TarCompression::Gzip)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(extract_dir.join("src/top.txt")).unwrap(),
            b"top level"
        );
        assert_eq!(
            std::fs::read(extract_dir.join("src/nested/inner.txt")).unwrap(),
            b"nested content"
        );
    }

    #[tokio::test]
    async fn create_7z_then_extract_round_trip_preserves_file_and_dir_structure() {
        let dir = scratch_dir("create_7z_round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top level").unwrap();
        std::fs::write(src_dir.join("nested/inner.txt"), b"nested content").unwrap();

        let sevenz_path = dir.join("out.7z");
        create_7z(vec![src_dir.clone()], sevenz_path.clone(), None)
            .await
            .unwrap();
        assert!(sevenz_path.exists());

        let extract_dir = dir.join("extracted");
        extract_7z(sevenz_path, extract_dir.clone(), None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(extract_dir.join("src/top.txt")).unwrap(),
            b"top level"
        );
        assert_eq!(
            std::fs::read(extract_dir.join("src/nested/inner.txt")).unwrap(),
            b"nested content"
        );
    }

    #[tokio::test]
    async fn create_7z_of_multiple_sources_from_different_parents() {
        let dir = scratch_dir("create_7z_multi_source");
        let a_dir = dir.join("a");
        let b_dir = dir.join("b");
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::create_dir_all(&b_dir).unwrap();
        std::fs::write(a_dir.join("one.txt"), b"one").unwrap();
        std::fs::write(b_dir.join("two.txt"), b"two").unwrap();

        let sevenz_path = dir.join("multi.7z");
        create_7z(
            vec![a_dir.join("one.txt"), b_dir.join("two.txt")],
            sevenz_path.clone(),
            None,
        )
        .await
        .unwrap();

        let extract_dir = dir.join("extracted");
        extract_7z(sevenz_path, extract_dir.clone(), None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(extract_dir.join("one.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(extract_dir.join("two.txt")).unwrap(), b"two");
    }

    #[tokio::test]
    async fn extract_rar_surfaces_unrars_own_error_for_a_nonexistent_archive() {
        // No .rar-creation tool is available to build a real fixture with
        // (see `extract_rar`'s doc comment - RAR is proprietary, there's no
        // create-side crate or bundled tool), so this verifies the actual
        // `unrar` process integration (args accepted, a failure mapped to
        // Result::Err) against a guaranteed-missing archive path, using
        // whatever real `unrar` happens to be installed on the machine
        // running this test - same "live/desktop-only, self-skipping"
        // spirit as the network_locations mount test and recent_dialog's
        // RecentManager test.
        let dir = scratch_dir("rar_missing_archive");
        let result = extract_rar(dir.join("does_not_exist.rar"), dir.join("dest"), None).await;
        match result {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping: unrar is not installed on this machine");
            }
            Err(_) => {} // unrar ran and reported its own error - the integration works end to end
            Ok(outcome) => {
                panic!("extracting a nonexistent archive should not succeed: {outcome:?}")
            }
        }
    }

    #[tokio::test]
    async fn extract_tar_oversized_entry_is_skipped_not_written_and_siblings_still_extract() {
        let dir = scratch_dir("tar_oversized_entry");
        let tar_path = dir.join("big.tar");
        {
            let file = std::fs::File::create(&tar_path).unwrap();
            let mut builder = tar::Builder::new(file);

            let mut big_header = tar::Header::new_gnu();
            big_header.set_size(1000);
            big_header.set_mode(0o644);
            big_header.set_cksum();
            builder
                .append_data(&mut big_header, "too_big.bin", &vec![0u8; 1000][..])
                .unwrap();

            let mut small_header = tar::Header::new_gnu();
            small_header.set_size(b"small enough".len() as u64);
            small_header.set_mode(0o644);
            small_header.set_cksum();
            builder
                .append_data(&mut small_header, "fine.txt", &b"small enough"[..])
                .unwrap();

            builder.finish().unwrap();
        }

        let dest = dir.join("dest");
        extract_tar_with_limits(
            tar_path,
            dest.clone(),
            TarCompression::Plain,
            100,
            1_000_000,
        )
        .await
        .unwrap();
        assert!(
            !dest.join("too_big.bin").exists(),
            "entry over the per-entry limit must be skipped"
        );
        assert_eq!(
            std::fs::read(dest.join("fine.txt")).unwrap(),
            b"small enough"
        );
    }

    #[tokio::test]
    async fn extract_7z_round_trip_preserves_file_and_dir_structure() {
        let dir = scratch_dir("7z_round_trip");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::write(src_dir.join("top.txt"), b"top level").unwrap();
        std::fs::write(src_dir.join("nested/inner.txt"), b"nested content").unwrap();

        let archive_path = dir.join("out.7z");
        sevenz_rust2::compress_to_path(&src_dir, &archive_path).unwrap();

        let extract_dir = dir.join("extracted");
        extract_7z(archive_path, extract_dir.clone(), None)
            .await
            .unwrap();

        // Unlike this test file's zip/tar round-trip tests (which
        // deliberately name entries "src/...", rooted under the source
        // directory's own name), sevenz_rust2::compress_to_path on a
        // directory names entries *relative to that directory itself* -
        // no extra "src/" prefix layer.
        assert_eq!(
            std::fs::read(extract_dir.join("top.txt")).unwrap(),
            b"top level"
        );
        assert_eq!(
            std::fs::read(extract_dir.join("nested/inner.txt")).unwrap(),
            b"nested content"
        );
    }

    #[tokio::test]
    async fn extract_7z_oversized_entry_is_skipped_not_written_and_siblings_still_extract() {
        let dir = scratch_dir("7z_oversized_entry");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("too_big.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(src_dir.join("fine.txt"), b"small enough").unwrap();

        let archive_path = dir.join("big.7z");
        sevenz_rust2::compress_to_path(&src_dir, &archive_path).unwrap();

        let dest = dir.join("dest");
        extract_7z_with_limits(archive_path, dest.clone(), None, 100, 1_000_000)
            .await
            .unwrap();
        assert!(
            !dest.join("too_big.bin").exists(),
            "entry over the per-entry limit must be skipped"
        );
        assert_eq!(
            std::fs::read(dest.join("fine.txt")).unwrap(),
            b"small enough"
        );
    }

    #[tokio::test]
    async fn extract_7z_total_size_over_budget_aborts_extraction() {
        let dir = scratch_dir("7z_total_budget");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        for i in 0..5 {
            std::fs::write(src_dir.join(format!("f{i}.bin")), vec![0u8; 100]).unwrap();
        }

        let archive_path = dir.join("many.7z");
        sevenz_rust2::compress_to_path(&src_dir, &archive_path).unwrap();

        let dest = dir.join("dest");
        // Each entry (100 bytes) is under the per-entry limit, but 5 of
        // them blow a 250-byte total budget - must abort with an error
        // rather than silently keep extracting past it.
        let result = extract_7z_with_limits(archive_path, dest, None, 1_000, 250).await;
        assert!(
            result.is_err(),
            "extraction must abort once the total budget is exceeded"
        );
    }

    #[tokio::test]
    async fn create_zip_with_password_round_trips_and_rejects_no_or_wrong_password() {
        let dir = scratch_dir("zip_password");
        let src_file = dir.join("secret.txt");
        std::fs::write(&src_file, b"top secret contents").unwrap();

        let zip_path = dir.join("secret.zip");
        create_zip(
            vec![src_file],
            zip_path.clone(),
            Some("correct horse".to_string()),
        )
        .await
        .unwrap();

        let dest = dir.join("dest");
        assert_eq!(
            extract_zip(zip_path.clone(), dest.clone(), None)
                .await
                .unwrap(),
            ExtractOutcome::PasswordRequired,
            "no password supplied against an encrypted archive"
        );
        assert_eq!(
            extract_zip(
                zip_path.clone(),
                dest.clone(),
                Some("wrong password".to_string())
            )
            .await
            .unwrap(),
            ExtractOutcome::WrongPassword
        );
        assert_eq!(
            extract_zip(zip_path, dest.clone(), Some("correct horse".to_string()))
                .await
                .unwrap(),
            ExtractOutcome::Done
        );
        assert_eq!(
            std::fs::read(dest.join("secret.txt")).unwrap(),
            b"top secret contents"
        );
    }

    #[tokio::test]
    async fn create_7z_with_password_round_trips_and_rejects_no_or_wrong_password() {
        let dir = scratch_dir("7z_password");
        let src_file = dir.join("secret.txt");
        std::fs::write(&src_file, b"top secret contents").unwrap();

        let sevenz_path = dir.join("secret.7z");
        create_7z(
            vec![src_file],
            sevenz_path.clone(),
            Some("correct horse".to_string()),
        )
        .await
        .unwrap();

        let dest = dir.join("dest");
        assert_eq!(
            extract_7z(sevenz_path.clone(), dest.clone(), None)
                .await
                .unwrap(),
            ExtractOutcome::PasswordRequired,
            "no password supplied against an encrypted archive"
        );
        assert_eq!(
            extract_7z(
                sevenz_path.clone(),
                dest.clone(),
                Some("wrong password".to_string())
            )
            .await
            .unwrap(),
            ExtractOutcome::WrongPassword
        );
        assert_eq!(
            extract_7z(sevenz_path, dest.clone(), Some("correct horse".to_string()))
                .await
                .unwrap(),
            ExtractOutcome::Done
        );
        assert_eq!(
            std::fs::read(dest.join("secret.txt")).unwrap(),
            b"top secret contents"
        );
    }
}
