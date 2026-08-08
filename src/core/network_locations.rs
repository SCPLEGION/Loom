use std::path::PathBuf;

use gio::prelude::*;

/// A currently-mounted GVfs network location (smb://, sftp://, ftp://, ...),
/// discovered live via `gio::VolumeMonitor` - never persisted here, since
/// GVfs itself is the source of truth for what's mounted right now, same as
/// `core::drives::list_mounted_drives` treats local drives as live state
/// rather than something this app owns.
pub struct NetworkMount {
    pub name: String,
    pub path: PathBuf,
}

/// Lists currently-mounted non-local GVfs mounts that expose a real local
/// path this app's `std::fs`-based scanning/file-ops can browse unmodified.
/// GVfs runs every mount through its `gvfsd-fuse` passthrough at
/// `$XDG_RUNTIME_DIR/gvfs/...`, so once mounted, a network share is just an
/// ordinary directory as far as the rest of this app is concerned - no
/// URI-based I/O path needed anywhere else in the codebase.
///
/// `is_native()` is the filter that keeps this list to network/GVfs mounts
/// only: local disk mounts (already covered by `core::drives`) report
/// `is_native() == true` since their root is a plain Unix path, not a GVfs
/// backend. A mount whose backend has no FUSE-exposed path (rare) is
/// skipped - this app has no fallback URI-based I/O for that case.
pub fn list_network_mounts() -> Vec<NetworkMount> {
    gio::VolumeMonitor::get()
        .mounts()
        .into_iter()
        .filter(|mount| !mount.root().is_native())
        .filter_map(|mount| {
            let path = mount.root().path()?;
            Some(NetworkMount {
                name: mount.name().to_string(),
                path,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use gio::prelude::*;

    // Real network access against a public anonymous FTP server, exercising
    // the exact mechanism `ui::connect_server_dialog` relies on:
    // `mount_enclosing_volume_future` + `gio::File::path()` resolving to a
    // real `gvfsd-fuse` local path that plain `std::fs` can then read. Not
    // run by default - `cargo test -- --ignored network_locations` to run
    // it explicitly, same opt-in convention as the indexer benchmark and
    // trash round-trip tests elsewhere in this codebase.
    type Outcome =
        std::rc::Rc<std::cell::RefCell<Option<Result<Option<std::path::PathBuf>, glib::Error>>>>;

    #[test]
    #[ignore]
    fn connect_to_server_round_trip_mounts_and_produces_a_browsable_local_path() {
        let main_loop = glib::MainLoop::new(None, false);
        let main_loop_quit = main_loop.clone();
        let outcome: Outcome = std::rc::Rc::new(std::cell::RefCell::new(None));
        let outcome_write = outcome.clone();

        glib::MainContext::default().spawn_local(async move {
            let file = gio::File::for_uri("ftp://ftp.gnu.org/");
            let mount_operation = gio::MountOperation::new();
            mount_operation.set_anonymous(true);
            mount_operation.connect_ask_password(
                |op, _message, _default_user, _default_domain, _flags| {
                    op.set_anonymous(true);
                    op.reply(gio::MountOperationResult::Handled);
                },
            );
            let result = file
                .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&mount_operation))
                .await;
            *outcome_write.borrow_mut() = Some(result.map(|()| file.path()));
            main_loop_quit.quit();
        });
        main_loop.run();

        let path = outcome
            .borrow_mut()
            .take()
            .expect("mount future completed")
            .expect("mount_enclosing_volume succeeded")
            .expect("gvfs exposed a local (gvfsd-fuse) path for the mount");

        // Just prove `std::fs` can transparently browse the gvfsd-fuse path -
        // not asserting on the anonymous FTP root's actual contents, which
        // this mirror happens to list as empty at "/" (verified independently
        // via the `gio list` CLI, so that's the server's behavior, not a bug
        // here) and could differ across servers/mirrors regardless.
        assert!(
            path.to_string_lossy().contains("gvfs"),
            "expected a gvfsd-fuse path, got {path:?}"
        );
        let metadata =
            std::fs::metadata(&path).expect("std::fs::metadata should read the mounted ftp root");
        assert!(
            metadata.is_dir(),
            "expected the mounted ftp root to be a directory"
        );
        std::fs::read_dir(&path).expect("std::fs::read_dir should succeed on the mounted ftp root");
    }
}
