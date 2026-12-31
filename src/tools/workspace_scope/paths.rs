//! Container-only path checks for the Read, Write and Edit tools and for
//! changed-path recording. Existing workspace path functions are not changed.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::Value;

use super::proc;
use super::snapshot;
use crate::tools::os_sandbox::secret_locations;
use crate::tools::sensitive_path::SensitivePathRefusal;

#[derive(Debug)]
pub(crate) enum Rejection {
    Credential(SensitivePathRefusal),
    Proc(String),
    Record(String),
    Pattern(String),
}

impl Rejection {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Credential(refusal) => refusal.to_string(),
            Self::Proc(path) => format!(
                "workspace_policy_blocked: `{path}` reads a protected /proc process environment path"
            ),
            Self::Record(path) => format!(
                "workspace_policy_blocked: `{path}` is a protected CommandAgent record or state location"
            ),
            Self::Pattern(pattern) => format!(
                "workspace_policy_blocked: pattern `{pattern}` can select a protected credential, /proc, or record location"
            ),
        }
    }

    pub(crate) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Credential(refusal) => anyhow::Error::new(refusal),
            other => anyhow::anyhow!("{}", other.message()),
        }
    }

    pub(crate) fn violation_kind(&self) -> &'static str {
        match self {
            Self::Credential(_) => "workspace_path_sensitive",
            Self::Proc(_) => "workspace_path_proc",
            Self::Record(_) => "workspace_path_record",
            Self::Pattern(_) => "workspace_path_pattern",
        }
    }
}

/// Normalize any path to an absolute lexical path without `.`/`..` components.
pub(crate) fn normalize_absolute(path: &Path) -> PathBuf {
    normalize_lexical_parts(path, Path::new("/"))
}

fn normalize_lexical_parts(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

/// Normalize a tool path argument (relative paths start at `--cwd`).
pub(crate) fn normalize_tool_path(root: &Path, raw: &str) -> anyhow::Result<PathBuf> {
    if raw.is_empty() {
        bail!("path is empty");
    }
    if raw.as_bytes().contains(&0) {
        bail!("path contains NUL byte");
    }
    if looks_like_windows_absolute(raw) {
        bail!("absolute path is not allowed: Windows drive paths are not supported");
    }
    let base = normalize_absolute(root);
    Ok(normalize_lexical_parts(Path::new(raw), &base))
}

fn looks_like_windows_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    raw.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

pub(crate) fn resolve_nearest_existing(path: &Path) -> PathBuf {
    secret_locations::resolve_nearest_existing(path)
}

pub(crate) fn resolve_for_compare(path: &Path) -> PathBuf {
    let absolute = normalize_absolute(path);
    resolve_nearest_existing(&absolute)
}

pub(crate) fn is_inside_root(root_canonical: &Path, path: &Path) -> bool {
    let path = normalize_absolute(path);
    path.starts_with(root_canonical)
}

fn canonical_root(root: &Path) -> PathBuf {
    let root = normalize_absolute(root);
    root.canonicalize().unwrap_or(root)
}

fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn credential_rule(path: &Path) -> Option<Rejection> {
    if let Some(rule) = crate::tools::sensitive_path::relative_path_rule(path) {
        return Some(Rejection::Credential(SensitivePathRefusal::new(
            display(path),
            rule,
        )));
    }
    let snapshot = snapshot()?;
    for location in &snapshot.home_secret_locations {
        if path.starts_with(location) {
            return Some(Rejection::Credential(SensitivePathRefusal::new(
                display(path),
                "home_secret",
            )));
        }
    }
    for location in &snapshot.run_secret_locations {
        if path.starts_with(location) {
            return Some(Rejection::Credential(SensitivePathRefusal::new(
                display(path),
                "run_secret",
            )));
        }
    }
    None
}

fn is_dev_stdio_path(path: &Path) -> bool {
    let mut components = path.components().filter_map(|component| match component {
        Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
        _ => None,
    });
    matches!(components.next().as_deref(), Some("dev"))
        && matches!(
            components.next().as_deref(),
            Some(value) if value == "stdin" || value == "stdout" || value == "stderr" || value == "fd"
        )
}

fn record_rule(path: &Path) -> Option<Rejection> {
    let snapshot = snapshot()?;
    let run_tmp = super::run_tmp_dir();
    let run_tmp_real = super::run_tmp_dir_real();
    if run_tmp.is_some_and(|tmp| path.starts_with(&tmp))
        || run_tmp_real.is_some_and(|tmp| path.starts_with(&tmp))
    {
        return None;
    }
    let has_engine_component = path.components().any(|component| match component {
        Component::Normal(part) => {
            matches!(part.to_str(), Some(".commandagent" | ".anvil"))
        }
        _ => false,
    });
    if has_engine_component {
        return Some(Rejection::Record(display(path)));
    }
    if path.starts_with(&snapshot.state_dir) || path.starts_with(&snapshot.state_dir_real) {
        return Some(Rejection::Record(display(path)));
    }
    if path.starts_with(&snapshot.spill_root) || path.starts_with(&snapshot.spill_root_real) {
        return Some(Rejection::Record(display(path)));
    }
    if snapshot
        .eval_events_path
        .as_ref()
        .is_some_and(|events| path == events)
        || snapshot
            .eval_events_path_real
            .as_ref()
            .is_some_and(|events| path == events)
    {
        return Some(Rejection::Record(display(path)));
    }
    for protected in &snapshot.protected_event_paths {
        if path == protected || path.starts_with(protected) {
            return Some(Rejection::Record(display(path)));
        }
    }
    if snapshot
        .completion_contract_path
        .as_ref()
        .is_some_and(|contract| path == contract)
        || snapshot
            .completion_contract_path_real
            .as_ref()
            .is_some_and(|contract| path == contract)
    {
        return Some(Rejection::Record(display(path)));
    }
    None
}

fn check_one_path(path: &Path, check_dev_stdio: bool) -> Option<Rejection> {
    if check_dev_stdio && is_dev_stdio_path(path) {
        return Some(Rejection::Record(display(path)));
    }
    if proc::is_proc_sensitive_path(path) {
        return Some(Rejection::Proc(display(path)));
    }
    if let Some(rejection) = credential_rule(path) {
        return Some(rejection);
    }
    record_rule(path)
}

/// Check a lexical path and its resolved target against the container's
/// credential, /proc and record protections.
pub(crate) fn check_path_pair(
    lexical: &Path,
    resolved: &Path,
    check_dev_stdio: bool,
) -> Option<Rejection> {
    if let Some(rejection) = check_one_path(lexical, check_dev_stdio) {
        return Some(rejection);
    }
    if resolved != lexical {
        return check_one_path(resolved, check_dev_stdio);
    }
    None
}

fn check_inside_workspace_policy(
    root: &Path,
    canonical_root: &Path,
    lexical: &Path,
    resolved: &Path,
) -> anyhow::Result<()> {
    for candidate in [lexical, resolved] {
        if candidate.starts_with(canonical_root) {
            crate::tools::workspace_policy::ensure_tool_path_allowed(
                root,
                candidate,
                crate::tools::workspace_policy::WorkspacePolicy::NormalTask,
            )?;
        }
    }
    Ok(())
}

/// Typed missing-read error for an outside/container target, so the loop can
/// count and later clear it after a successful Read of the same path.
#[derive(Debug, thiserror::Error)]
#[error("read_path_missing: path does not exist: {raw}; no content was read")]
pub(crate) struct ContainerMissingRead {
    pub(crate) raw: String,
    pub(crate) path: PathBuf,
}

pub(crate) fn container_missing_read_from_error(
    error: &anyhow::Error,
) -> Option<&ContainerMissingRead> {
    error.downcast_ref()
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedRead {
    pub(crate) resolved: PathBuf,
}

pub(crate) fn prepare_read(root: &Path, raw: &str) -> anyhow::Result<PreparedRead> {
    let lexical = normalize_tool_path(root, raw)?;
    let resolved = resolve_nearest_existing(&lexical);
    let canonical_root = canonical_root(root);
    check_inside_workspace_policy(root, &canonical_root, &lexical, &resolved)?;
    if let Some(rejection) = check_path_pair(&lexical, &resolved, true) {
        return Err(rejection.into_error());
    }
    match std::fs::symlink_metadata(&resolved) {
        Ok(_) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(anyhow::Error::new(ContainerMissingRead {
                raw: raw.to_string(),
                path: resolved,
            }));
        }
        Err(error) => return Err(anyhow::anyhow!("{error}: {raw}")),
    }
    Ok(PreparedRead { resolved })
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedWrite {
    pub(crate) lexical: PathBuf,
    pub(crate) resolved: PathBuf,
    pub(crate) real_parent: PathBuf,
    pub(crate) leaf: OsString,
}

pub(crate) fn prepare_write_edit(root: &Path, raw: &str) -> anyhow::Result<PreparedWrite> {
    let lexical = normalize_tool_path(root, raw)?;
    let Some(leaf) = lexical.file_name().map(ToOwned::to_owned) else {
        bail!("path is empty");
    };
    let parent = lexical
        .parent()
        .context("path has no parent directory")?
        .to_path_buf();
    let real_parent = resolve_nearest_existing(&parent);
    let resolved = real_parent.join(&leaf);
    if std::fs::symlink_metadata(&lexical).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        bail!(
            "symlink_write_blocked: refusing to write through {}",
            lexical.display()
        );
    }
    let canonical_root = canonical_root(root);
    check_inside_workspace_policy(root, &canonical_root, &lexical, &resolved)?;
    if let Some(rejection) = check_path_pair(&lexical, &resolved, true) {
        return Err(rejection.into_error());
    }
    Ok(PreparedWrite {
        lexical,
        resolved,
        real_parent,
        leaf,
    })
}

/// Early container check for a built-in tool argument before approval.
pub(crate) fn container_argument_rejection(
    name: &str,
    arguments: &Value,
    root: &Path,
) -> Option<anyhow::Error> {
    let _ = snapshot()?;
    match name {
        "Read" => {
            let raw = arguments.get("path")?.as_str()?;
            prepare_read(root, raw)
                .err()
                .filter(|error| crate::tools::read_missing::missing_read_path(error).is_none())
        }
        "Write" | "Edit" => {
            let raw = arguments.get("path")?.as_str()?;
            prepare_write_edit(root, raw).err()
        }
        _ => None,
    }
}

/// Record the changed path for a container Write/Edit: a workspace-relative
/// string inside the root and the canonical absolute string outside it.
pub(crate) fn container_changed_path(root: &Path, arguments: &Value) -> Option<String> {
    let raw = arguments.get("path")?.as_str()?;
    let lexical = normalize_tool_path(root, raw).ok()?;
    let resolved = resolve_nearest_existing(&lexical);
    let root = canonical_root(root);
    if let Ok(relative) = resolved.strip_prefix(&root) {
        return Some(relative.to_string_lossy().replace('\\', "/"));
    }
    Some(display(&resolved))
}

/// Key used for an outside Read success in the missing-read tracker.
pub(crate) fn container_read_key(root: &Path, raw: &str) -> Option<PathBuf> {
    let lexical = normalize_tool_path(root, raw).ok()?;
    Some(resolve_nearest_existing(&lexical))
}

pub(crate) fn credential_locations() -> Vec<PathBuf> {
    let Some(snapshot) = snapshot() else {
        return Vec::new();
    };
    let mut locations = snapshot.home_secret_locations.clone();
    locations.extend(snapshot.run_secret_locations.iter().cloned());
    locations
}

pub(crate) fn record_locations() -> Vec<PathBuf> {
    let Some(snapshot) = snapshot() else {
        return Vec::new();
    };
    let mut locations = vec![
        snapshot.workspace_root.join(".commandagent"),
        snapshot.workspace_root.join(".anvil"),
        snapshot.state_dir.clone(),
        snapshot.state_dir_real.clone(),
        snapshot.spill_root.clone(),
        snapshot.spill_root_real.clone(),
    ];
    if let Some(events) = &snapshot.eval_events_path {
        locations.push(events.clone());
    }
    if let Some(events) = &snapshot.eval_events_path_real {
        locations.push(events.clone());
    }
    if let Some(contract) = &snapshot.completion_contract_path {
        locations.push(contract.clone());
    }
    if let Some(contract) = &snapshot.completion_contract_path_real {
        locations.push(contract.clone());
    }
    locations.extend(snapshot.protected_event_paths.iter().cloned());
    locations
}

/// Every fixed protected place: credential locations, records and state, the
/// `/dev` descriptor entries, and one `/proc` process entry that stands for all.
pub(crate) fn protected_places() -> Vec<PathBuf> {
    let mut places = credential_locations();
    places.extend(record_locations());
    places.extend(
        [
            "/dev/fd",
            "/dev/stdin",
            "/dev/stdout",
            "/dev/stderr",
            "/proc/self/environ",
        ]
        .map(PathBuf::from),
    );
    places.sort();
    places.dedup();
    places
}

/// Whether `path` is a protected credential, /proc or record path, without
/// resolving symlinks (used after a word was normalized).
pub(crate) fn rejection_for_word_path(path: &Path) -> Option<Rejection> {
    let resolved = resolve_nearest_existing(path);
    check_path_pair(path, &resolved, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::registry::tool_error_kind;
    use crate::tools::workspace_scope::{ScopeGuard, install_for_test};
    use serde_json::json;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        _guard: ScopeGuard,
    }

    fn fixture() -> Fixture {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/issue1656-paths");
        std::fs::create_dir_all(&scratch).unwrap();
        let temp = tempfile::Builder::new()
            .prefix("scope-")
            .tempdir_in(&scratch)
            .unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("workspace");
        let home = base.join("home");
        let state = home.join(".local/state/commandagent");
        let spill = base.join("spill");
        let events = base.join("run-evidence/events.jsonl");
        for directory in [&root, &home, &state, &spill, events.parent().unwrap()] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let guard = install_for_test(true, &root, &home, &state, Some(&events), &spill);
        Fixture {
            _temp: temp,
            root,
            home,
            _guard: guard,
        }
    }

    #[cfg(unix)]
    #[test]
    fn protected_places_are_refused_before_missing_directly_and_through_links() {
        let fixture = fixture();
        let open = fixture.root.join("open");
        std::fs::create_dir_all(&open).unwrap();

        let kube = fixture.home.join(".kube");
        std::fs::create_dir_all(&kube).unwrap();
        std::fs::write(kube.join("config"), "not a real key").unwrap();
        std::os::unix::fs::symlink(&kube, open.join("cred-link")).unwrap();

        let records = fixture.root.join(".commandagent");
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("events.jsonl"), "{}").unwrap();
        std::os::unix::fs::symlink(&records, open.join("record-link")).unwrap();

        std::os::unix::fs::symlink("/proc", open.join("proc-link")).unwrap();

        let pid = std::process::id();
        let proc_link = open.join("proc-link").join(pid.to_string());

        let inside_missing_env_dir = fixture.root.join("missing-env-dir");
        std::fs::create_dir_all(&inside_missing_env_dir).unwrap();
        let env_inside = fixture.root.join(".env");
        std::fs::write(&env_inside, "MADE_UP=not-a-key\n").unwrap();
        let env_inside_missing = inside_missing_env_dir.join(".env");
        let base = fixture.root.parent().unwrap();
        let outside_env_dir = base.join("outside-env");
        let outside_missing_env_dir = base.join("outside-missing-env");
        std::fs::create_dir_all(&outside_env_dir).unwrap();
        std::fs::create_dir_all(&outside_missing_env_dir).unwrap();
        let env_outside = outside_env_dir.join(".env");
        std::fs::write(&env_outside, "MADE_UP=not-a-key\n").unwrap();
        let env_outside_missing = outside_missing_env_dir.join(".env");
        std::os::unix::fs::symlink(&env_inside, open.join("env-link")).unwrap();
        std::os::unix::fs::symlink(&env_inside_missing, open.join("missing-env-link")).unwrap();
        std::os::unix::fs::symlink(&env_outside, open.join("outside-env-link")).unwrap();
        std::os::unix::fs::symlink(&env_outside_missing, open.join("missing-outside-env-link"))
            .unwrap();

        let paths = vec![
            kube.join("config"),
            kube.join("missing-credential"),
            open.join("cred-link/config"),
            open.join("cred-link/missing-credential"),
            records.join("events.jsonl"),
            records.join("missing-record"),
            open.join("record-link/events.jsonl"),
            open.join("record-link/missing-record"),
            PathBuf::from(format!("/proc/{pid}/environ")),
            PathBuf::from(format!("/proc/{pid}/fd/missing-proc")),
            proc_link.join("environ"),
            proc_link.join("fd/missing-proc"),
            env_inside,
            env_inside_missing,
            open.join("env-link"),
            open.join("missing-env-link"),
            env_outside,
            env_outside_missing,
            open.join("outside-env-link"),
            open.join("missing-outside-env-link"),
        ];
        let mut kinds = Vec::new();
        for path in paths {
            let raw = path.to_string_lossy().into_owned();
            let error = prepare_read(&fixture.root, &raw).unwrap_err();
            let kind = tool_error_kind(&error);
            assert_eq!(kind, "workspace_policy_blocked", "{raw}: {error:#}");
            assert!(
                !error.to_string().contains("path does not exist"),
                "{raw}: {error:#}"
            );
            let rejection =
                container_argument_rejection("Read", &json!({"path": raw}), &fixture.root)
                    .unwrap_or_else(|| panic!("container_argument_rejection must refuse {raw}"));
            assert_eq!(tool_error_kind(&rejection), kind, "{raw}: {rejection:#}");
            kinds.push(kind);
        }
        assert!(
            kinds.windows(2).all(|window| window[0] == window[1]),
            "{kinds:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_protected_path_named_read_path_missing_is_refused_by_type_not_text() {
        let fixture = fixture();
        let records = fixture.root.join(".commandagent");
        std::fs::create_dir_all(&records).unwrap();
        let open = fixture.root.join("open");
        std::fs::create_dir_all(&open).unwrap();
        std::os::unix::fs::symlink(&records, open.join("record-link")).unwrap();
        let pid = std::process::id();
        for path in [
            records.join("read_path_missing"),
            open.join("record-link/read_path_missing"),
            PathBuf::from(format!("/proc/{pid}/fd/read_path_missing")),
        ] {
            let raw = path.to_string_lossy().into_owned();
            let error = prepare_read(&fixture.root, &raw).unwrap_err();
            assert_eq!(
                tool_error_kind(&error),
                "workspace_policy_blocked",
                "{raw}: {error:#}"
            );
            assert!(
                !error.to_string().contains("path does not exist"),
                "{raw}: {error:#}"
            );
            let rejection =
                container_argument_rejection("Read", &json!({"path": raw}), &fixture.root)
                    .unwrap_or_else(|| {
                        panic!("must refuse {raw}, not filter it as a missing Read")
                    });
            assert_eq!(
                tool_error_kind(&rejection),
                "workspace_policy_blocked",
                "{raw}: {rejection:#}"
            );
        }
    }

    #[test]
    fn a_missing_read_named_read_path_missing_is_still_missing() {
        let fixture = fixture();
        let raw = fixture
            .root
            .join("read_path_missing.txt")
            .to_string_lossy()
            .into_owned();
        let error = prepare_read(&fixture.root, &raw).unwrap_err();
        assert_eq!(tool_error_kind(&error), "read_path_missing", "{error:#}");
        assert!(
            container_argument_rejection("Read", &json!({"path": raw}), &fixture.root).is_none(),
            "a missing path must not be refused before approval"
        );
    }

    #[test]
    fn a_parent_that_is_not_a_folder_is_still_missing() {
        let fixture = fixture();
        std::fs::write(fixture.root.join("plain.txt"), "not a folder").unwrap();
        let raw = fixture
            .root
            .join("plain.txt/child")
            .to_string_lossy()
            .into_owned();
        let error = prepare_read(&fixture.root, &raw).unwrap_err();
        assert_eq!(tool_error_kind(&error), "read_path_missing", "{error:#}");
        assert!(
            container_argument_rejection("Read", &json!({"path": raw}), &fixture.root).is_none(),
            "a path below a plain file must not be refused before approval"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_search_permission_is_not_a_missing_read() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = fixture();
        let locked = fixture
            .root
            .parent()
            .unwrap()
            .join("locked-parent")
            .join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        let original = std::fs::metadata(&locked).unwrap().permissions();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            std::fs::set_permissions(&locked, original).unwrap();
            // A root process can still read the 000 mode folder, so the error cannot be seen.
            return;
        }
        let raw = locked.join("child.txt").to_string_lossy().into_owned();
        let error = prepare_read(&fixture.root, &raw).unwrap_err();
        let rejection = container_argument_rejection("Read", &json!({"path": raw}), &fixture.root);
        std::fs::set_permissions(&locked, original).unwrap();
        assert!(
            !error.to_string().contains("read_path_missing"),
            "{error:#}"
        );
        assert!(
            error.to_string().contains(&raw),
            "the error keeps the raw path: {error:#}"
        );
        assert_eq!(tool_error_kind(&error), "tool_execution_error", "{error:#}");
        assert!(
            !crate::tools::registry::recoverable_tool_error(&error),
            "{error:#}"
        );
        assert!(
            container_missing_read_from_error(&error).is_none(),
            "{error:#}"
        );
        assert!(
            rejection.is_some(),
            "a permission error must not be filtered as a missing Read"
        );
    }
}
