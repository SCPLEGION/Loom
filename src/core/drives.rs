use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;

// Pure data layer, no GTK/glib imports: same layering discipline as
// fs_model.rs / file_ops.rs.

#[derive(Debug, Clone)]
pub struct Drive {
    pub label: String,
    pub mount_point: PathBuf,
    // Bare device name as `lsblk` reports it (e.g. "sdb1", not "/dev/sdb1")
    // - `set_drive_label` uses this to build the UDisks2 object path
    // (`/org/freedesktop/UDisks2/block_devices/<device>`), the standard
    // convention UDisks2 itself uses for that path.
    pub device: String,
}

#[derive(Deserialize)]
struct LsblkOutput {
    blockdevices: Vec<BlockDevice>,
}

#[derive(Deserialize)]
struct BlockDevice {
    name: String,
    label: Option<String>,
    mountpoint: Option<String>,
    #[serde(default)]
    children: Vec<BlockDevice>,
}

/// Only mount points under these conventional user-mount prefixes are
/// surfaced as "drives" - this is what excludes system partitions like
/// `/boot`, `/boot/efi`, `/var/log`, `/` itself (already shown as
/// "Filesystem" in Places), and swap (`[SWAP]`, not a real path at all).
fn is_user_mount(mount_point: &str) -> bool {
    mount_point.starts_with("/mnt/")
        || mount_point.starts_with("/media/")
        || mount_point.starts_with("/run/media/")
}

fn collect_mounted(devices: &[BlockDevice], out: &mut Vec<Drive>) {
    for dev in devices {
        if let Some(mp) = &dev.mountpoint
            && is_user_mount(mp)
        {
            let label = dev
                .label
                .clone()
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| dev.name.clone());
            out.push(Drive {
                label,
                mount_point: PathBuf::from(mp),
                device: dev.name.clone(),
            });
        }
        if !dev.children.is_empty() {
            collect_mounted(&dev.children, out);
        }
    }
}

/// Lists currently mounted drives under conventional user-mount locations
/// (`/mnt`, `/media`, `/run/media`) by shelling out to `lsblk -J` and
/// parsing its JSON output. Runs synchronously (a single `lsblk` call is a
/// fast sysfs read, comparable in cost to the `directories::UserDirs`
/// lookups already done synchronously for the static Places section) - not
/// worth the complexity of a background round-trip for a one-time,
/// millisecond-scale call at sidebar-build time. Never panics: any failure
/// (missing binary, non-zero exit, malformed JSON) is logged and yields an
/// empty list rather than breaking sidebar construction.
pub fn list_mounted_drives() -> Vec<Drive> {
    let output = match Command::new("lsblk")
        .args(["-J", "-o", "NAME,LABEL,MOUNTPOINT"])
        .output()
    {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            tracing::warn!(
                "lsblk exited with a failure status: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            return Vec::new();
        }
        Err(e) => {
            tracing::warn!("failed to run lsblk: {e}");
            return Vec::new();
        }
    };

    let parsed: LsblkOutput = match serde_json::from_slice(&output.stdout) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("failed to parse lsblk JSON output: {e}");
            return Vec::new();
        }
    };

    let mut drives = Vec::new();
    collect_mounted(&parsed.blockdevices, &mut drives);
    drives
}

/// Renames a mounted drive's filesystem label via UDisks2's D-Bus API
/// (`org.freedesktop.UDisks2.Filesystem.SetLabel`) - the same mechanism
/// GNOME Disks/Nautilus use, so no direct per-filesystem-type `mkfs`/
/// `*label` tool is needed here. `device` is the bare name `lsblk` reports
/// (e.g. "sdb1"), used to build the standard `/org/freedesktop/UDisks2/
/// block_devices/<device>` object path UDisks2 itself uses.
///
/// Requires a running polkit authentication agent for this privileged
/// operation - the same prerequisite GNOME Disks has on every desktop that
/// ships one (GNOME, KDE, ...). Whatever UDisks2 itself returns (e.g. "not
/// authorized", "filesystem busy") propagates back as `zbus::Error` rather
/// than being pre-validated here.
pub async fn set_drive_label(device: &str, new_label: &str) -> zbus::Result<()> {
    let connection = zbus::Connection::system().await?;
    let object_path = format!("/org/freedesktop/UDisks2/block_devices/{device}");
    connection
        .call_method(
            Some("org.freedesktop.UDisks2"),
            object_path.as_str(),
            Some("org.freedesktop.UDisks2.Filesystem"),
            "SetLabel",
            &(
                new_label,
                std::collections::HashMap::<&str, zbus::zvariant::Value>::new(),
            ),
        )
        .await?;
    Ok(())
}
