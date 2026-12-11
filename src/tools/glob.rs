use std::path::Path;

use anyhow::Context;
use globset::{Glob, GlobSetBuilder};
use ignore::WalkBuilder;

use super::workspace_policy::{WorkspacePolicy, should_skip_path};

pub fn run(root: &Path, pattern: &str, policy: WorkspacePolicy) -> anyhow::Result<String> {
    let mut builder = GlobSetBuilder::new();
    builder.add(Glob::new(pattern).with_context(|| format!("invalid glob pattern: {pattern}"))?);
    let set = builder.build().context("invalid glob pattern")?;
    let mut out = Vec::new();
    let mut excluded = 0usize;
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .parents(true)
        .build();
    for entry in walker {
        let entry = entry?;
        let path = entry.path();
        if path != root && super::sensitive_path::sensitive_skip(root, path).is_some() {
            excluded += 1;
            continue;
        }
        if path == root || should_skip_path(root, path, policy) {
            continue;
        }
        // Issue #1332: an ordinary-named file link was listed even when it
        // resolved to hidden metadata. Resolve it and apply the same policy to
        // the resolved path; a link that cannot be resolved is skipped. The
        // walker's own entry type decides whether to look.
        let symlink_or_unknown = match entry.file_type() {
            Some(kind) => kind.is_symlink(),
            None => true,
        };
        if symlink_or_unknown && super::symlink_walk_guard::resolved_hidden_skip(root, path, policy)
        {
            continue;
        }
        if path.is_dir() {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(path);
        if set.is_match(rel) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    out.sort();
    let mut result = out.join("\n");
    if excluded > 0 {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&super::sensitive_path::exclusion_notice(excluded));
    }
    Ok(result)
}
