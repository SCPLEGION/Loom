//! Streaming file checksums (SHA-256 + MD5) for the Properties dialog.
//! GTK-free and blocking: callers run it inside `spawn_blocking`.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use md5::Md5;
use sha2::{Digest, Sha256};

/// Read granularity. Fixed small chunks keep memory flat for multi-GB files.
const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checksums {
    pub sha256: String,
    pub md5: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hashes everything `reader` yields, computing both digests in one pass.
/// Returns `Ok(None)` if `cancel` was raised mid-way (dialog closed).
pub fn hash_reader<R: Read>(
    mut reader: R,
    cancel: &AtomicBool,
) -> std::io::Result<Option<Checksums>> {
    let mut sha = Sha256::new();
    let mut md5 = Md5::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        md5.update(&buf[..n]);
    }
    Ok(Some(Checksums {
        sha256: hex(&sha.finalize()),
        md5: hex(&md5.finalize()),
    }))
}

pub fn hash_file(path: &Path, cancel: &AtomicBool) -> std::io::Result<Option<Checksums>> {
    hash_reader(crate::core::file_ops::open_regular(path)?, cancel)
}

/// Which digest a pasted hash could be, going by hex length alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Sha256,
}

/// Compares `expected` (pasted by the user: any case, stray whitespace) with
/// the computed digests. `None` means the length matches neither algorithm,
/// so the UI can say "not an MD5/SHA-256 hash" instead of a bare mismatch.
pub fn verify(expected: &str, computed: &Checksums) -> Option<(Algorithm, bool)> {
    let expected: String = expected
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    match expected.len() {
        32 => Some((Algorithm::Md5, expected == computed.md5)),
        64 => Some((Algorithm::Sha256, expected == computed.sha256)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const EMPTY_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";
    const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const ABC_MD5: &str = "900150983cd24fb0d6963f7d28e17f72";

    fn run(data: &[u8]) -> Checksums {
        hash_reader(data, &AtomicBool::new(false)).unwrap().unwrap()
    }

    #[test]
    fn empty_input_matches_known_vectors() {
        let c = run(b"");
        assert_eq!(c.sha256, EMPTY_SHA);
        assert_eq!(c.md5, EMPTY_MD5);
    }

    #[test]
    fn abc_matches_known_vectors() {
        let c = run(b"abc");
        assert_eq!(c.sha256, ABC_SHA);
        assert_eq!(c.md5, ABC_MD5);
    }

    #[test]
    fn input_larger_than_one_chunk_hashes_correctly() {
        // 1,000,000 'a' - the classic SHA-256 / MD5 long-message vector.
        let c = run(&vec![b'a'; 1_000_000]);
        assert_eq!(
            c.sha256,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        assert_eq!(c.md5, "7707d6ae4e027c70eea2a935c2296f21");
    }

    #[test]
    fn cancelled_hash_returns_none() {
        assert!(
            hash_reader(&b"abc"[..], &AtomicBool::new(true))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn hash_file_reads_from_disk() {
        let path = std::env::temp_dir().join(format!("loom_checksum_{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let c = hash_file(&path, &AtomicBool::new(false)).unwrap().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(c.md5, ABC_MD5);
    }

    #[test]
    fn verify_is_case_and_whitespace_insensitive_and_picks_algorithm_by_length() {
        let c = run(b"abc");
        let upper = format!("  {}\n", ABC_SHA.to_uppercase());
        assert_eq!(verify(&upper, &c), Some((Algorithm::Sha256, true)));
        assert_eq!(verify(ABC_MD5, &c), Some((Algorithm::Md5, true)));
        assert_eq!(verify(EMPTY_MD5, &c), Some((Algorithm::Md5, false)));
        assert_eq!(verify(EMPTY_SHA, &c), Some((Algorithm::Sha256, false)));
        assert_eq!(verify("abc123", &c), None);
    }
}
