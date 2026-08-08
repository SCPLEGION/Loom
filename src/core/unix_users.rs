//! Resolves numeric Unix uid/gid to human-readable names for the file
//! view's optional Owner/Group columns - `ls -l`-equivalent behavior,
//! without a new dependency: `/etc/passwd`/`/etc/group` are plain,
//! well-documented text files, and parsing them directly avoids pulling in
//! a whole crate (`uzers`, `nix`, ...) for two lookup tables. Falls back to
//! the raw numeric id (never fails/panics) for anything not in those files
//! - most commonly accounts that come from LDAP/sssd/systemd-homed rather
//!   than local `/etc/passwd`, which is expected and not an error.

use std::collections::HashMap;
use std::sync::OnceLock;

fn parse_id_name_map(path: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let Ok(contents) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in contents.lines() {
        // Format: `name:password:id:...` (passwd has more fields, group
        // has fewer - only the first three are ever needed here).
        let mut fields = line.splitn(4, ':');
        let Some(name) = fields.next() else { continue };
        let Some(_password) = fields.next() else {
            continue;
        };
        let Some(id_str) = fields.next() else {
            continue;
        };
        if let Ok(id) = id_str.parse::<u32>() {
            map.insert(id, name.to_string());
        }
    }
    map
}

fn users() -> &'static HashMap<u32, String> {
    static USERS: OnceLock<HashMap<u32, String>> = OnceLock::new();
    USERS.get_or_init(|| parse_id_name_map("/etc/passwd"))
}

fn groups() -> &'static HashMap<u32, String> {
    static GROUPS: OnceLock<HashMap<u32, String>> = OnceLock::new();
    GROUPS.get_or_init(|| parse_id_name_map("/etc/group"))
}

/// Username for `uid`, or its decimal string if not found in `/etc/passwd`.
pub fn user_name(uid: u32) -> String {
    users()
        .get(&uid)
        .cloned()
        .unwrap_or_else(|| uid.to_string())
}

/// Group name for `gid`, or its decimal string if not found in `/etc/group`.
pub fn group_name(gid: u32) -> String {
    groups()
        .get(&gid)
        .cloned()
        .unwrap_or_else(|| gid.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_id_name_map_reads_name_and_id_from_well_formed_lines() {
        let dir = std::env::temp_dir().join(format!(
            "filemanager_unix_users_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fake_passwd");
        std::fs::write(
            &path,
            "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/zsh\n",
        )
        .unwrap();

        let map = parse_id_name_map(path.to_str().unwrap());
        assert_eq!(map.get(&0), Some(&"root".to_string()));
        assert_eq!(map.get(&1000), Some(&"alice".to_string()));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_id_name_map_skips_malformed_lines_without_panicking() {
        let dir = std::env::temp_dir().join(format!(
            "filemanager_unix_users_test_malformed_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fake_passwd");
        std::fs::write(
            &path,
            "not-enough-fields\n\nroot:x:0:0:root:/root:/bin/bash\n",
        )
        .unwrap();

        let map = parse_id_name_map(path.to_str().unwrap());
        assert_eq!(map.get(&0), Some(&"root".to_string()));
        assert_eq!(map.len(), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_id_name_map_on_a_missing_file_returns_an_empty_map_not_an_error() {
        let map = parse_id_name_map("/this/path/does/not/exist/at/all");
        assert!(map.is_empty());
    }

    #[test]
    fn user_name_and_group_name_fall_back_to_the_numeric_id() {
        // An id astronomically unlikely to exist in any real /etc/passwd or
        // /etc/group on the machine running this test.
        assert_eq!(user_name(u32::MAX), u32::MAX.to_string());
        assert_eq!(group_name(u32::MAX), u32::MAX.to_string());
    }
}
