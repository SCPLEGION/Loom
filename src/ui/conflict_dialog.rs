use libadwaita as adw;
use libadwaita::prelude::*;

use crate::core::file_ops::{ConflictPolicy, TransferItem};

/// Asks what to do when `conflicts` (items whose destination already
/// exists) are about to be pasted/moved. One answer applies to the whole
/// batch. Cancel (or closing the dialog) never calls `on_choice`.
pub fn ask_conflicts(
    parent: Option<&gtk::Window>,
    conflicts: &[TransferItem],
    on_choice: impl Fn(ConflictPolicy) + 'static,
) {
    let Some(first) = conflicts.first() else {
        return;
    };
    let folder = first
        .dst
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "the destination folder".to_string());

    let (heading, body) = if conflicts.len() == 1 {
        let name = first
            .dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        (
            format!("Replace \u{201c}{name}\u{201d}?"),
            format!("An item with this name already exists in \u{201c}{folder}\u{201d}."),
        )
    } else {
        (
            format!("{} files already exist", conflicts.len()),
            format!(
                "{} items with the same names already exist in \u{201c}{folder}\u{201d}.",
                conflicts.len()
            ),
        )
    };

    let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("skip", "Skip");
    dialog.add_response("keep", "Keep Both");
    dialog.add_response("replace", "Replace");
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);

    dialog.connect_response(None, move |_, response| match response {
        "skip" => on_choice(ConflictPolicy::Skip),
        "keep" => on_choice(ConflictPolicy::KeepBoth),
        "replace" => on_choice(ConflictPolicy::Replace),
        _ => {}
    });
    dialog.present(parent);
}
