use std::collections::HashMap;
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
/// directory, then moves the files destined for it via
/// `file_ops::move_paths` (grouped by target directory since `move_paths`
/// takes a single destination dir) - reuses the existing move logic rather
/// than reimplementing it.
pub async fn execute_organize(plan: Vec<OrganizePlanItem>) -> std::io::Result<()> {
    let mut groups: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for item in plan {
        let Some(target_dir) = item.to.parent().map(|p| p.to_path_buf()) else {
            continue;
        };
        groups.entry(target_dir).or_default().push(item.from);
    }

    for (target_dir, sources) in groups {
        let dir_for_create = target_dir.clone();
        tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir_for_create))
            .await
            .expect("create_dir_all task panicked")?;
        crate::core::file_ops::move_paths(sources, target_dir).await?;
    }
    Ok(())
}
