//! Pure path predicate for Linux `/proc` process environment and fd paths.

use std::path::{Component, Path};

fn normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn is_sensitive_leaf(name: &str) -> bool {
    matches!(
        name,
        "environ" | "mem" | "cmdline" | "fd" | "root" | "cwd" | "maps" | "auxv"
    )
}

/// Sensitive `/proc` path: `environ`, `mem`, `cmdline`, `fd` and anything below
/// `fd/`, at `/proc/<seg>/...` and `/proc/<seg>/task/<tid>/...`.
pub(crate) fn is_proc_sensitive_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let components = normal_components(path);
    if components.first().map(String::as_str) != Some("proc") {
        return false;
    }
    let rest = &components[1..];
    let Some(after_seg) = rest.get(1) else {
        return false;
    };
    if is_sensitive_leaf(after_seg) {
        return true;
    }
    if after_seg == "task" {
        let Some(after_tid) = rest.get(3) else {
            return false;
        };
        return is_sensitive_leaf(after_tid);
    }
    false
}

fn is_process_segment(segment: &str) -> bool {
    matches!(segment, "self" | "thread-self")
        || (!segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_digit()))
}

/// Whole `/proc` process directory reads: `/proc`, `/proc/<pid>`,
/// `/proc/<pid>/task`, `/proc/<pid>/task/<tid>`. System entries such as
/// `/proc/cpuinfo`, `/proc/stat`, `/proc/meminfo`, and `/proc/net/route` are
/// not process directories.
pub(crate) fn is_proc_directory_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let components = normal_components(path);
    if components.first().map(String::as_str) != Some("proc") {
        return false;
    }
    let rest = &components[1..];
    match rest {
        [] => true,
        [pid] if is_process_segment(pid) => true,
        [pid, task] if is_process_segment(pid) && task == "task" => true,
        [pid, task, tid]
            if is_process_segment(pid) && task == "task" && is_process_segment(tid) =>
        {
            true
        }
        _ => false,
    }
}
