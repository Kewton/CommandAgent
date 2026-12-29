use super::{
    Config, Path, PathBuf, emit_compile_rollback_skipped, workspace_relative_handoff_path,
    writable_workspace_source_path,
};
use crate::tools::host_write::{
    MutationOutcome, Operation, host_writes_refused, permit_unless, write_file, write_file_status,
};

pub(crate) fn restore_regeneration_target(config: &Config, target: &Path, before: &[u8]) {
    let _ = write_file(
        &config.workspace_root,
        target,
        before,
        "compile_regeneration_restore",
    );
}

pub(super) fn restore_paths(
    config: &Config,
    failing_paths: &[String],
    snapshot_paths: &[PathBuf],
    exhausted_reason: &str,
) -> anyhow::Result<Option<(Vec<String>, Vec<String>)>> {
    if host_writes_refused() {
        let mut any_refused = false;
        for (rel, snapshot) in failing_paths.iter().zip(snapshot_paths.iter()) {
            let Some(destination) = writable_workspace_source_path(&config.workspace_root, rel)
            else {
                emit_compile_rollback_skipped(
                    config,
                    failing_paths,
                    exhausted_reason,
                    &format!("restore_path_rejected:{rel}"),
                );
                return Ok(None);
            };
            let content = std::fs::read(snapshot)?;
            let already_satisfied = std::fs::read(&destination)
                .ok()
                .is_some_and(|existing| existing == content);
            if !permit_unless(
                &config.workspace_root,
                &destination,
                Operation::Write,
                "compile_rollback",
                already_satisfied,
            ) {
                any_refused = true;
            }
        }
        if any_refused {
            return Ok(None);
        }
    }
    let mut restored_paths = Vec::new();
    let mut origins = Vec::new();
    for (rel, snapshot) in failing_paths.iter().zip(snapshot_paths.iter()) {
        let Some(destination) = writable_workspace_source_path(&config.workspace_root, rel) else {
            emit_compile_rollback_skipped(
                config,
                failing_paths,
                exhausted_reason,
                &format!("restore_path_rejected:{rel}"),
            );
            return Ok(None);
        };
        let content = std::fs::read(snapshot)?;
        let outcome = write_file_status(
            &config.workspace_root,
            &destination,
            &content,
            "compile_rollback",
        )?;
        if outcome != MutationOutcome::Applied {
            return Ok(None);
        }
        restored_paths.push(rel.clone());
        origins.push(workspace_relative_handoff_path(snapshot));
    }
    Ok(Some((restored_paths, origins)))
}
