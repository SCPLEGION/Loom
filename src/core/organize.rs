use std::path::PathBuf;

use crate::core::config::CategoryRule;
use crate::core::fs_model::scan_directory;

// Pure async planning/execution logic, no GTK/glib imports: same layering
// discipline as file_ops.rs/fs_model.rs.

#[derive(Debug, Clone)]
pub struct OrganizePlanItem {
    pub from: PathBuf,
    pub to: PathBuf,
    // Not read by the current one-line confirmation summary (which groups by
    // target subfolder instead), but kept on the plan item - and public - as
    // the natural place for a future richer per-rule breakdown to read from.
    #[allow(dead_code)]
    pub rule_name: String,
}

/// Scans `dir` and computes where each file would move to under `rules`,
/// without touching the filesystem beyond the read-only scan. Only files
/// matched by an enabled rule with `auto_organize == true` are included -
/// "auto_organize" means "eligible when Organize is explicitly run", never
/// "runs automatically in the background" (see `AppState::organize_now`,
/// which is only ever invoked by an explicit user action).
///
/// Files already at their target location, or whose target path already
/// exists, are skipped rather than overwritten - this app has no
/// undo/redo, so silently clobbering an existing file is not an option a
/// planning pass should ever produce; a real conflict-resolution UI is out
/// of scope for this pass.
pub async fn plan_organize(
    dir: PathBuf,
    rules: Vec<CategoryRule>,
) -> std::io::Result<Vec<OrganizePlanItem>> {
    let entries = scan_directory(dir.clone()).await?;
    let mut plan = Vec::new();
    for entry in entries {
        if entry.is_dir {
            continue;
        }
        let Some(rule) = crate::core::categorize::classify(&entry, &rules) else {
            continue;
        };
        if !rule.auto_organize {
            continue;
        }
        let sub = std::path::Path::new(&rule.target_subfolder);
        if sub.is_absolute()
            || sub
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            eprintln!(
                "organize: skipping rule \"{}\": unsafe target subfolder \"{}\"",
                rule.name, rule.target_subfolder
            );
            continue;
        }
        let to = dir.join(&rule.target_subfolder).join(&entry.name);
        if to == entry.path || to.exists() {
            continue;
        }
        plan.push(OrganizePlanItem {
            from: entry.path,
            to,
            rule_name: rule.name.clone(),
        });
    }
    Ok(plan)
}

/// Executes a previously computed plan: creates each distinct target
/// directory, then moves each file via `file_ops::move_paths`. Targets that
/// appeared since planning are skipped, never overwritten; returns how many.
pub async fn execute_organize(plan: Vec<OrganizePlanItem>) -> std::io::Result<usize> {
    let mut skipped = 0;
    for item in plan {
        let Some(target_dir) = item.to.parent().map(|p| p.to_path_buf()) else {
            continue;
        };
        tokio::task::spawn_blocking(move || std::fs::create_dir_all(&target_dir))
            .await
            .expect("create_dir_all task panicked")?;
        match crate::core::file_ops::move_paths(vec![(item.from, item.to)]).await {
            (_, None) => {}
            (_, Some(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => skipped += 1,
            (_, Some(e)) => return Err(e),
        }
    }
    Ok(skipped)
}
