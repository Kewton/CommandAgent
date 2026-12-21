#![cfg(unix)]

//! Issue #1416 integration coverage: truncated Bash streams saved to the
//! session spill file, scrubbed multiline secrets with matching line numbers,
//! guidance and not-saved markers, confinement boundary examples, output
//! annotation, and the synthetic corpus fixture. No test mutates the process
//! environment; every store receives an explicit temporary root.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use commandagent::sensitive_data::{
    REDACTED, SecretCatalog, install_scope, reset_scopes_for_tests,
};
use commandagent::tools::bash::{
    BashOutcomeKind, annotate_outside_workspace_output_with_allowed_dirs,
    path_confinement_rejection_with_allowed_read_dirs, run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::{
    SpillSave, SpillSkipReason, SpillStore, StreamKind, not_saved_guidance, quote_spill_path,
};

static SCOPE_LOCK: Mutex<()> = Mutex::new(());

fn scope_guard() -> MutexGuard<'static, ()> {
    SCOPE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct ScopeReset;

impl Drop for ScopeReset {
    fn drop(&mut self) {
        reset_scopes_for_tests();
    }
}

fn target_tmp(name: &str) -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("issue1416-{name}"));
    fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}

fn workspace_in(temp: &tempfile::TempDir) -> PathBuf {
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    ws.canonicalize().unwrap()
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

fn event_lines(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn marker_line(text: &str) -> &str {
    let start = text.find("[commandagent:").expect("marker line");
    let end = text[start..]
        .find('\n')
        .map(|offset| start + offset)
        .unwrap_or(text.len());
    &text[start..end]
}

/// Splits a marker line into the #1415 marker and the appended spill guidance.
fn split_marker_guidance(marker: &str) -> (&str, &str) {
    if let Some(index) = marker.find("]; ") {
        (&marker[..=index], &marker[index + 3..])
    } else {
        (marker, "")
    }
}

fn parse_omitted_lines(base_marker: &str) -> (usize, usize) {
    let prefix = "[commandagent: bash output truncated: omitted lines ";
    let rest = base_marker.strip_prefix(prefix).expect("line marker");
    let range = rest.split_whitespace().next().expect("range");
    let (first, last) = range.split_once('-').expect("range separator");
    (first.parse().unwrap(), last.parse().unwrap())
}

fn unquote_path(token: &str) -> PathBuf {
    if token.len() >= 2 && token.starts_with('\'') && token.ends_with('\'') {
        PathBuf::from(token[1..token.len() - 1].replace("'\\''", "'"))
    } else {
        PathBuf::from(token)
    }
}

fn saved_path_from_marker(marker: &str) -> PathBuf {
    let after = marker
        .split_once("saved to ")
        .unwrap_or_else(|| panic!("no saved-to guidance in {marker}"))
        .1;
    let token = after.split(';').next().unwrap().trim();
    unquote_path(token)
}

fn sed_range(marker: &str) -> (usize, usize) {
    let after = marker
        .split_once("sed -n '")
        .unwrap_or_else(|| panic!("no sed guidance in {marker}"))
        .1;
    let range = after.split_once("p'").expect("sed range end").0;
    let (first, last) = range.split_once(',').expect("sed range");
    (first.parse().unwrap(), last.parse().unwrap())
}

fn not_saved_reason(marker: &str) -> &str {
    marker
        .split_once("full output not saved: ")
        .unwrap_or_else(|| panic!("no not-saved reason in {marker}"))
        .1
}

fn run_bash(
    command: &str,
    workspace: &Path,
    store: &SpillStore,
) -> commandagent::tools::bash::BashOutcome {
    run_structured_cancel_and_force_with_spill(
        command,
        workspace,
        false,
        Duration::from_secs(30),
        || false,
        || false,
        store,
    )
    .expect("structured outcome")
}

#[test]
fn issue1416_bash_truncated_output_saved_at_0600_with_sed_guidance() {
    let temp = target_tmp("bash-spill");
    let ws = workspace_in(&temp);
    let store_root = temp.path().join("spill");
    let events = temp.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &store_root,
        "sess-1416",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let command = "awk 'BEGIN { for (i = 1; i <= 10000; i++) print i }'";
    let outcome = run_bash(command, &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let expected: String = (1..=10_000).map(|number| format!("{number}\n")).collect();
    assert!(outcome.stdout.starts_with("1\n"), "{}", outcome.stdout);
    assert!(outcome.stdout.ends_with("10000\n"), "{}", outcome.stdout);
    let marker = marker_line(&outcome.stdout);
    let (base_marker, guidance) = split_marker_guidance(marker);
    assert!(base_marker.starts_with("[commandagent: bash output truncated: omitted lines "));
    assert!(guidance.starts_with("full output saved to "), "{guidance}");
    assert!(guidance.contains("or grep -n PATTERN "), "{guidance}");
    assert!(
        guidance.ends_with("(at most 200 lines per call)"),
        "{guidance}"
    );

    let saved_path = saved_path_from_marker(marker);
    assert!(saved_path.is_file(), "{}", saved_path.display());
    let bash_dir = store.bash_dir().unwrap();
    assert!(
        saved_path.starts_with(&bash_dir),
        "{} vs {}",
        saved_path.display(),
        bash_dir.display()
    );
    assert_eq!(
        saved_path
            .parent()
            .unwrap()
            .file_name()
            .and_then(|name| name.to_str()),
        Some("bash")
    );
    assert_eq!(
        saved_path.file_name().and_then(|name| name.to_str()),
        Some("001-stdout.log")
    );
    assert_eq!(mode_of(&saved_path), 0o600);
    let saved = fs::read_to_string(&saved_path).unwrap();
    assert_eq!(saved, expected);
    assert_eq!(saved.lines().count(), 10_000);

    let marker_start = outcome.stdout.find("[commandagent:").unwrap();
    let marker_end = marker_start + outcome.stdout[marker_start..].find('\n').unwrap();
    let head_text = &outcome.stdout[..marker_start];
    let tail_text = &outcome.stdout[marker_end + 1..];
    let head_lines = head_text.lines().count();
    let tail_lines = tail_text.lines().count();
    let (first, last) = parse_omitted_lines(base_marker);
    assert_eq!(first, head_lines + 1);
    assert_eq!(last, 10_000 - tail_lines);
    let expected_range = (first, (first + 199).min(last));
    assert_eq!(sed_range(marker), expected_range, "{marker}");

    let saved_lines: Vec<&str> = saved.lines().collect();
    assert_eq!(saved_lines[first - 1], format!("{first}"));
    assert_eq!(saved_lines[last - 1], format!("{last}"));
    let saved_head: String = saved_lines
        .iter()
        .take(head_lines)
        .map(|line| format!("{line}\n"))
        .collect();
    let saved_tail: String = saved_lines
        .iter()
        .skip(saved_lines.len() - tail_lines)
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(saved_head, head_text);
    assert_eq!(saved_tail, tail_text);

    let events_seen = event_lines(&events);
    let spilled: Vec<&serde_json::Value> = events_seen
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1, "{events_seen:?}");
    let spilled = spilled[0];
    assert_eq!(spilled["stream"], "stdout");
    assert_eq!(spilled["bytes"], expected.len());
    assert_eq!(spilled["lines"], 10_000);
    assert_eq!(spilled["file_truncated"], false);
    assert_eq!(spilled["session_total_bytes"], expected.len());
    assert_eq!(spilled["spill_index"], 1);
    assert!(spilled.get("path").is_none(), "{spilled}");

    // Not truncated: nothing is saved and no guidance is added.
    let small = run_bash("printf 'small\\n'", &ws, &store);
    assert_eq!(small.kind, BashOutcomeKind::Success);
    assert!(small.stdout.contains("small"));
    assert!(!small.stdout.contains("bash output truncated"));
    assert!(!small.stdout.contains("full output saved to"));
    assert_eq!(fs::read_dir(&bash_dir).unwrap().count(), 1);
    let events_after_small = event_lines(&events);
    assert_eq!(
        events_after_small
            .iter()
            .filter(|event| event["event"] == "bash_output_spilled")
            .count(),
        1
    );

    // stderr uses the same spill handling and its own file name.
    let stderr_outcome = run_bash(
        "awk 'BEGIN { for (i = 1; i <= 10000; i++) print i }' >&2",
        &ws,
        &store,
    );
    assert_eq!(stderr_outcome.kind, BashOutcomeKind::Success);
    let stderr_marker = marker_line(&stderr_outcome.stderr);
    let stderr_path = saved_path_from_marker(stderr_marker);
    assert!(
        stderr_path.to_string_lossy().ends_with("-stderr.log"),
        "{}",
        stderr_path.display()
    );
    assert_eq!(mode_of(&stderr_path), 0o600);
    assert_eq!(fs::read_to_string(&stderr_path).unwrap(), expected);
}

#[test]
fn issue1416_bash_spill_scrubs_multiline_secret_and_keeps_line_numbers() {
    let _scope = scope_guard();
    let _reset = ScopeReset;
    reset_scopes_for_tests();
    let temp = target_tmp("scrub");
    let ws = workspace_in(&temp);
    let secret = "SYNTHETIC_1416_SECRET_FIRST_PART\nSYNTHETIC_1416_SECRET_SECOND_PART";
    let mut content = String::new();
    for index in 1..=950 {
        if index == 400 {
            content.push_str(secret);
            content.push('\n');
        } else {
            content.push_str(&format!("line {index:04} payload payload\n"));
        }
    }
    let expected = content.replace(secret, REDACTED);
    assert!(expected.len() > 24_000, "{}", expected.len());
    assert_ne!(expected, content);
    assert!(!expected.contains("SYNTHETIC_1416_SECRET"));
    fs::write(ws.join("data.txt"), &content).unwrap();

    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_API_KEY", secret)
        .unwrap();
    install_scope(catalog, Some(&ws), None);

    let store_root = temp.path().join("spill");
    let store = SpillStore::with_root(&store_root, "sess-scrub", false, SystemTime::now(), None);
    let outcome = run_bash("cat data.txt", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let marker = marker_line(&outcome.stdout);
    let (base_marker, _) = split_marker_guidance(marker);
    let saved_path = saved_path_from_marker(marker);
    let saved = fs::read_to_string(&saved_path).unwrap();
    assert_eq!(saved, expected);
    assert!(!saved.contains("SYNTHETIC_1416_SECRET"));
    assert!(saved.contains(REDACTED));
    assert_eq!(mode_of(&saved_path), 0o600);

    let marker_start = outcome.stdout.find("[commandagent:").unwrap();
    let marker_end = marker_start + outcome.stdout[marker_start..].find('\n').unwrap();
    let head_text = &outcome.stdout[..marker_start];
    let tail_text = &outcome.stdout[marker_end + 1..];
    let head_lines = head_text.lines().count();
    let tail_lines = tail_text.lines().count();
    let saved_lines: Vec<&str> = saved.lines().collect();
    let (first, last) = parse_omitted_lines(base_marker);
    assert_eq!(first, head_lines + 1);
    assert_eq!(last, saved_lines.len() - tail_lines);
    let saved_head: String = saved_lines
        .iter()
        .take(head_lines)
        .map(|line| format!("{line}\n"))
        .collect();
    let saved_tail: String = saved_lines
        .iter()
        .skip(saved_lines.len() - tail_lines)
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(saved_head, head_text);
    assert_eq!(saved_tail, tail_text);
    assert_eq!(sed_range(marker), (first, (first + 199).min(last)));
}

#[test]
fn issue1416_bash_not_saved_marker_covers_unsafe_io_and_limit() {
    let temp = target_tmp("not-saved");
    let ws = workspace_in(&temp);
    let big = "awk 'BEGIN { for (i = 1; i <= 10000; i++) print i }'";

    // unsafe_dir: a too-wide root is refused and left as it is.
    let root = temp.path().join("unsafe-root");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o640)).unwrap();
    let events = temp.path().join("unsafe-events.jsonl");
    let store = SpillStore::with_root(
        &root,
        "sess-unsafe",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );
    let outcome = run_bash(big, &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let marker = marker_line(&outcome.stdout);
    assert_eq!(not_saved_reason(marker), "unsafe_dir");
    assert_eq!(mode_of(&root), 0o640);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    let emitted = event_lines(&events);
    assert!(emitted.iter().any(|event| {
        event["event"] == "bash_output_spill_skipped" && event["reason"] == "unsafe_dir"
    }));
    drop(store);

    // io_error: the held bash dir becomes unwritable after the store opens.
    let root = temp.path().join("io-root");
    let events = temp.path().join("io-events.jsonl");
    let store = SpillStore::with_root(
        &root,
        "sess-io",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );
    let bash_dir = store.bash_dir().unwrap();
    fs::set_permissions(&bash_dir, fs::Permissions::from_mode(0o400)).unwrap();
    let outcome = run_bash(big, &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let marker = marker_line(&outcome.stdout);
    assert_eq!(not_saved_reason(marker), "io_error");
    assert_eq!(fs::read_dir(&bash_dir).unwrap().count(), 0);
    let emitted = event_lines(&events);
    assert!(emitted.iter().any(|event| {
        event["event"] == "bash_output_spill_skipped" && event["reason"] == "io_error"
    }));
    drop(store);

    // spill_limit: 256 files already used, so the next stream is not saved.
    let root = temp.path().join("limit-root");
    let events = temp.path().join("limit-events.jsonl");
    let store = SpillStore::with_root(
        &root,
        "sess-limit",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );
    for _ in 0..256 {
        assert!(matches!(
            store.save_bash(StreamKind::Stdout, "ok\n"),
            SpillSave::Saved(_)
        ));
    }
    let outcome = run_bash(big, &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let marker = marker_line(&outcome.stdout);
    assert_eq!(not_saved_reason(marker), "spill_limit");
    let emitted = event_lines(&events);
    assert!(emitted.iter().any(|event| {
        event["event"] == "bash_output_spill_skipped" && event["reason"] == "spill_limit"
    }));
    assert!(
        emitted.iter().any(|event| {
            event["event"] == "bash_output_spilled" && event["spill_index"] == 256
        })
    );

    assert_eq!(
        not_saved_guidance(SpillSkipReason::UnsafeDir),
        "full output not saved: unsafe_dir"
    );
    assert_eq!(
        not_saved_guidance(SpillSkipReason::SpillLimit),
        "full output not saved: spill_limit"
    );
    assert_eq!(
        not_saved_guidance(SpillSkipReason::IoError),
        "full output not saved: io_error"
    );
    assert_eq!(
        not_saved_guidance(SpillSkipReason::UnsupportedPlatform),
        "full output not saved: unsupported_platform"
    );
}

#[test]
fn issue1416_confinement_allows_own_session_and_refuses_all_boundaries() {
    let temp = target_tmp("confinement");
    let ws = workspace_in(&temp);
    let store_root = temp.path().join("spill");
    let now = SystemTime::now();
    let store = SpillStore::with_root(&store_root, "sess-own", false, now, None);
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "own-bash-content\n") else {
        panic!("save bash");
    };
    let kev = store.save_kev_blob("blob_01", "own-kev-content\n").unwrap();
    let dirs = store.allowed_read_dirs();
    let bash_dir = store.bash_dir().unwrap();
    let bash_file_name = saved
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let canonical_bash_file = dirs[0].join(&bash_file_name);
    let canonical_kev_file = dirs[1].join("blob_01.log");
    let bash_dir_quoted = quote_spill_path(&bash_dir.to_string_lossy());
    let link = bash_dir.join("link.log");
    std::os::unix::fs::symlink(&saved.path, &link).unwrap();
    let relative_link = ws.join("spill-link");
    std::os::unix::fs::symlink(&saved.path, &relative_link).unwrap();
    let sibling = store.session_dir().unwrap().join("bash-sibling");
    fs::create_dir(&sibling).unwrap();
    fs::write(sibling.join("secret.txt"), "sibling").unwrap();
    let other = SpillStore::with_root(&store_root, "sess-other", false, now, None);
    let SpillSave::Saved(other_saved) = other.save_bash(StreamKind::Stdout, "other-content\n")
    else {
        panic!("save other");
    };

    let allowed = [
        (
            format!("cat {}", quote_spill_path(&saved.path.to_string_lossy())),
            "own-bash-content",
        ),
        (
            format!(
                "cat {}",
                quote_spill_path(&canonical_bash_file.to_string_lossy())
            ),
            "own-bash-content",
        ),
        (
            format!("cat {}", quote_spill_path(&kev.to_string_lossy())),
            "own-kev-content",
        ),
        (
            format!(
                "cat {}",
                quote_spill_path(&canonical_kev_file.to_string_lossy())
            ),
            "own-kev-content",
        ),
    ];
    for (command, expected) in allowed {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_none(),
            "{command}"
        );
        let outcome = run_bash(&command, &ws, &store);
        assert_eq!(
            outcome.kind,
            BashOutcomeKind::Success,
            "{command}: {}",
            outcome.summary
        );
        assert!(
            outcome.stdout.contains(expected),
            "{command}: {}",
            outcome.stdout
        );
    }

    let rejected = [
        format!(
            "cat {}",
            quote_spill_path(&other_saved.path.to_string_lossy())
        ),
        format!(
            "cat {}",
            quote_spill_path(&sibling.join("secret.txt").to_string_lossy())
        ),
        format!("cat {bash_dir_quoted}/../bash/{bash_file_name}"),
        format!("cat {bash_dir_quoted}/../kev/blob_01.log"),
        format!("cat {}", quote_spill_path(&link.to_string_lossy())),
        "cat spill-link".to_string(),
        format!("printf x > {bash_dir_quoted}/write.log"),
        format!("PATH={bash_dir_quoted} ls"),
        format!("cat {bash_dir_quoted}/*.log"),
    ];
    for command in rejected {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_some(),
            "{command} must be rejected"
        );
        let outcome = run_bash(&command, &ws, &store);
        assert_eq!(
            outcome.kind,
            BashOutcomeKind::Blocked,
            "{command}: {}",
            outcome.summary
        );
    }
    assert!(!bash_dir.join("write.log").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn issue1416_linux_tmp_root_keeps_existing_tmp_allowance_for_other_session() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let ws = workspace_in(&temp);
    let store_root = temp.path().join("spill");
    let now = SystemTime::now();
    let store = SpillStore::with_root(&store_root, "sess-own", false, now, None);
    let SpillSave::Saved(own) = store.save_bash(StreamKind::Stdout, "own\n") else {
        panic!("save own");
    };
    let other = SpillStore::with_root(&store_root, "sess-other", false, now, None);
    let SpillSave::Saved(other_saved) = other.save_bash(StreamKind::Stdout, "other\n") else {
        panic!("save other");
    };
    let dirs = store.allowed_read_dirs();
    let own_command = format!("cat {}", quote_spill_path(&own.path.to_string_lossy()));
    let other_command = format!(
        "cat {}",
        quote_spill_path(&other_saved.path.to_string_lossy())
    );
    assert!(path_confinement_rejection_with_allowed_read_dirs(&own_command, &ws, &dirs).is_none());
    // Current behavior under the Linux `/tmp` system-prefix allowance: another
    // session's directory below `/tmp` is admitted by the existing check.
    assert!(
        path_confinement_rejection_with_allowed_read_dirs(&other_command, &ws, &dirs).is_none(),
        "existing /tmp allowance admits another session dir on Linux"
    );
}

#[test]
fn issue1416_saved_output_refuses_mutating_forms_without_touching_the_file() {
    use std::io::Read as _;

    let temp = target_tmp("readonly-reject");
    let ws = workspace_in(&temp);
    let whole_text = (1..=20)
        .map(|index| format!("alpha line {index:02}\n"))
        .collect::<String>();
    fs::write(ws.join("a.txt"), &whole_text).unwrap();
    let store_root = temp.path().join("spill");
    let store = SpillStore::with_root(&store_root, "sess-readonly", false, SystemTime::now(), None);
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, &whole_text) else {
        panic!("save bash");
    };
    let kev = store.save_kev_blob("blob_01", "kev-alpha line\n").unwrap();
    let dirs = store.allowed_read_dirs();
    let bash_dir = store.bash_dir().unwrap();
    let p = quote_spill_path(&saved.path.to_string_lossy());
    let bash_dir_q = quote_spill_path(&bash_dir.to_string_lossy());
    let kev_q = quote_spill_path(&kev.to_string_lossy());
    let before = fs::read(&saved.path).unwrap();
    let before_meta = fs::symlink_metadata(&saved.path).unwrap();
    let nlink = before_meta.nlink();

    let mut commands = Vec::new();
    for template in [
        "sed -i '' 's/x/y/' {P}",
        "sed -i.bak 's/x/y/' {P}",
        "perl -i -pe 's/x/y/' {P}",
        "sort a.txt -o {P}",
        "sort -o {P} a.txt",
        "rsync a.txt {P}",
        "python3 w.py {P}",
        "tar -cf {P} a.txt",
        "git diff --no-index --output={P} /dev/null a.txt",
        "find {P} -delete",
        "unlink {P}",
        "mv {P} gone.txt",
        "ln {P} hard.txt",
        "cp a.txt {P}",
        "rm {P}",
        "gzip {P}",
        "patch {P} a.txt",
        "ed {P}",
        "ex -sc wq {P}",
        "shred {P}",
        "split a.txt {P}",
        "uniq a.txt {P}",
        "xattr -w a b {P}",
        "chflags uchg {P}",
        "sed -n '1p' {P} -i",
        "sed -n 'w {P}' a.txt",
        "sed -n '1w out' {P}",
        "sed -n -e '1p' {P}",
        "cat {P} | tee {P}",
        "cat {P} | python3 w.py",
        "cat {P}; rm {P}",
        "cat {P} && rm {P}",
        "cat {P}\nrm {P}",
        "cat {P} > {P}",
        "echo $(rm {P})",
        "env sed -n '1p' {P}",
        "/usr/bin/sed -n '1p' {P}",
        "xargs rm < {P}",
        "grep -f {P} a.txt",
        "grep -r x {DIR}",
        "tail -f {P}",
        "sh -c 'cat {P}'",
        "A=1 cat {P}",
    ] {
        commands.push(
            template
                .replace("{P}", &p)
                .replace("{DIR}", bash_dir_q.as_str()),
        );
    }

    let read_only_reason = "saved command output is read-only: use cat, head, tail, sed -n 'A,Bp', grep or wc, optionally joined by |";
    for command in &commands {
        let rejection = path_confinement_rejection_with_allowed_read_dirs(command, &ws, &dirs)
            .unwrap_or_else(|| panic!("judgment must reject {command}"));
        let outcome = run_bash(command, &ws, &store);
        assert_eq!(
            outcome.kind,
            BashOutcomeKind::Blocked,
            "{command}: {}",
            outcome.summary
        );
        let same = fs::read(&saved.path).unwrap() == before;
        assert!(same, "{command} changed content");
        let meta = fs::symlink_metadata(&saved.path).unwrap();
        assert_eq!(meta.nlink(), nlink, "{command} changed nlink");
        assert!(saved.path.exists(), "{command} removed the file");
        assert!(!ws.join("gone.txt").exists(), "{command} created gone.txt");
        assert!(!ws.join("hard.txt").exists(), "{command} created hard.txt");
        assert!(!ws.join("out").exists(), "{command} created out");
        if matches!(
            command.as_str(),
            c if c.starts_with("sed -i")
                || c.starts_with("gzip ")
                || c.starts_with("tail -f ")
                || c.starts_with("A=1 cat ")
                || c.starts_with("/usr/bin/sed ")
                || (c.starts_with("cat ") && c.contains("python3"))
        ) {
            assert!(
                rejection.reason.starts_with(read_only_reason),
                "{command}: {}",
                rejection.reason
            );
        }
    }

    // Direct file reads still pass the read-only form check.
    for command in [
        format!("cat {p}"),
        format!("sed -n '1,5p' {p}"),
        format!("tail -c +1 {p} | head -c 100"),
        format!("grep -n -o alpha {p}"),
        format!("sed -n '1,200p' {kev_q}"),
    ] {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_none(),
            "{command}"
        );
        let outcome = run_bash(&command, &ws, &store);
        assert_eq!(
            outcome.kind,
            BashOutcomeKind::Success,
            "{command}: {}",
            outcome.summary
        );
        assert!(!outcome.stdout.is_empty(), "{command}: {}", outcome.stdout);
    }
    let mut file = fs::File::open(&saved.path).unwrap();
    let mut after = String::new();
    file.read_to_string(&mut after).unwrap();
    assert_eq!(after, whole_text);
}

#[test]
fn issue1416_saved_output_allows_every_read_only_form_and_guidance_command() {
    let temp = target_tmp("readonly-allow");
    let ws = workspace_in(&temp);
    let content = "alpha line 1\nbeta line 2\n";
    let store_root = temp.path().join("spill");
    let store = SpillStore::with_root(&store_root, "sess-allow", false, SystemTime::now(), None);
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, content) else {
        panic!("save bash");
    };
    let kev = store.save_kev_blob("blob_01", "kev alpha line\n").unwrap();
    let dirs = store.allowed_read_dirs();
    let p = quote_spill_path(&saved.path.to_string_lossy());
    let kev_q = quote_spill_path(&kev.to_string_lossy());
    let ws_q = quote_spill_path(&ws.to_string_lossy());

    let guidance_commands = [
        format!("sed -n '1,200p' {p}"),
        format!("grep -n PATTERN {p}"),
        format!("tail -c +1 {p} | head -c 3000"),
        format!("grep -n -o PATTERN {p}"),
        format!("sed -n '1,200p' {kev_q}"),
    ];
    let forms = [
        format!("cat {p}"),
        format!("cat -n {p}"),
        format!("cat -b {p}"),
        format!("cat -s {p}"),
        format!("cat -ns {p}"),
        format!("cat -nbs {p}"),
        format!("cat {p} -n"),
        format!("head -n 5 {p}"),
        format!("head -n5 {p}"),
        format!("head -c 10 {p}"),
        format!("head -c10 {p}"),
        format!("head -5 {p}"),
        format!("tail -n +5 {p}"),
        format!("tail -n+5 {p}"),
        format!("tail -n 5 {p}"),
        format!("tail -c +5 {p}"),
        format!("tail -c+5 {p}"),
        format!("tail -c 10 {p}"),
        format!("tail -c10 {p}"),
        format!("tail -5 {p}"),
        format!("sed -n '1p' {p}"),
        format!("sed -n '1,5p' {p}"),
        format!("sed -n '1,$p' {p}"),
        format!("sed -n '$p' {p}"),
        format!("sed -n '1p;2p' {p}"),
        format!("grep -n alpha {p}"),
        format!("grep -i alpha {p}"),
        format!("grep -n -o alpha {p}"),
        format!("grep -ni alpha {p}"),
        format!("grep -A 3 alpha {p}"),
        format!("grep -A3 alpha {p}"),
        format!("grep -B 2 alpha {p}"),
        format!("grep -C 1 alpha {p}"),
        format!("grep -m 4 alpha {p}"),
        format!("grep -m4 alpha {p}"),
        format!("grep -e alpha {p}"),
        format!("grep -n -e 'alpha line' {p}"),
        format!("grep -n alpha {p} -i"),
        format!("wc -l {p}"),
        format!("wc -c {p}"),
        format!("wc -w {p}"),
        format!("wc -m {p}"),
        format!("cat {p} | head -n 5"),
        format!("sed -n '1,5p' {p} | grep -n alpha"),
        format!("cat {p} | wc -l"),
        format!("cd {ws_q} && sed -n '1,2p' {p}"),
        format!("cd {ws_q} && cat {p} | head -n 5"),
    ];

    for command in guidance_commands.iter().chain(forms.iter()) {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(command, &ws, &dirs).is_none(),
            "{command}"
        );
    }
    let executed = [
        format!("cat {p}"),
        format!("head -n 5 {p}"),
        format!("tail -n 5 {p}"),
        format!("sed -n '1,5p' {p}"),
        format!("grep -n alpha {p}"),
        format!("wc -l {p}"),
        format!("cat {p} | head -n 5"),
        format!("cd {ws_q} && sed -n '1,2p' {p}"),
    ];
    for command in guidance_commands.iter().chain(executed.iter()) {
        if command.contains("PATTERN") {
            continue;
        }
        let outcome = run_bash(command, &ws, &store);
        assert_eq!(
            outcome.kind,
            BashOutcomeKind::Success,
            "{command}: {}",
            outcome.summary
        );
    }
    assert_eq!(fs::read_to_string(&saved.path).unwrap(), content);
}

#[cfg(target_os = "linux")]
#[test]
fn issue1416_linux_tmp_root_restricts_own_saved_output_to_read_only_forms() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let ws = workspace_in(&temp);
    let store_root = temp.path().join("spill");
    let store = SpillStore::with_root(&store_root, "sess-own", false, SystemTime::now(), None);
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "own alpha\n") else {
        panic!("save own");
    };
    let dirs = store.allowed_read_dirs();
    let p = quote_spill_path(&saved.path.to_string_lossy());
    let before = fs::read(&saved.path).unwrap();
    let before_nlink = fs::symlink_metadata(&saved.path).unwrap().nlink();
    for command in [
        format!("sed -i '' 's/own/other/' {p}"),
        format!("find {p} -delete"),
        format!("mv {p} gone.txt"),
    ] {
        let rejection = path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs)
            .unwrap_or_else(|| panic!("must reject {command}"));
        assert!(
            rejection
                .reason
                .starts_with("saved command output is read-only:"),
            "{command}: {}",
            rejection.reason
        );
        let outcome = run_bash(&command, &ws, &store);
        assert_eq!(outcome.kind, BashOutcomeKind::Blocked, "{command}");
        assert!(fs::read(&saved.path).unwrap() == before, "{command}");
        assert_eq!(
            fs::symlink_metadata(&saved.path).unwrap().nlink(),
            before_nlink,
            "{command}"
        );
    }
    for command in [format!("cat {p}"), format!("sed -n '1p' {p}")] {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_none(),
            "{command}"
        );
        let outcome = run_bash(&command, &ws, &store);
        assert_eq!(outcome.kind, BashOutcomeKind::Success, "{command}");
        assert!(outcome.stdout.contains("own alpha"), "{command}");
    }
}

#[test]
fn issue1416_annotate_does_not_mark_display_or_canonical_spill_paths() {
    let temp = target_tmp("annotate");
    let ws = workspace_in(&temp);
    let store_root = temp.path().join("spill");
    let store = SpillStore::with_root(&store_root, "sess-annotate", false, SystemTime::now(), None);
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "x\n") else {
        panic!("save");
    };
    let kev = store.save_kev_blob("blob_01", "y\n").unwrap();
    let dirs = store.allowed_read_dirs();
    let canonical_bash = dirs[0].join(saved.path.file_name().unwrap());
    let canonical_kev = dirs[1].join(kev.file_name().unwrap());
    let lines = [
        format!("{}:42:hello", saved.path.display()),
        format!("{}:7:hello", canonical_bash.display()),
        format!("{}:9:hello", kev.display()),
        format!("{}:11:hello", canonical_kev.display()),
        saved.path.display().to_string(),
        canonical_bash.display().to_string(),
    ];
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let annotated =
        annotate_outside_workspace_output_with_allowed_dirs(&text, &ws, &store.annotation_dirs());
    assert_eq!(annotated, text);
    assert!(!annotated.contains("[outside workspace root — do not reference]"));

    let outside = "/issue1416-outside/secret.txt\n";
    let annotated =
        annotate_outside_workspace_output_with_allowed_dirs(outside, &ws, &store.annotation_dirs());
    assert!(annotated.contains("[outside workspace root — do not reference]"));
}

#[test]
fn issue1416_corpus_fixture_records_event_shapes_and_confinement_boundaries() {
    let fixture = include_str!("corpus/apps/issue1416-bash-output-spill/fixtures/cases.json");
    let manifest = include_str!("corpus/apps/issue1416-bash-output-spill/source-manifest.json");
    let value: serde_json::Value = serde_json::from_str(fixture).unwrap();
    let manifest_value: serde_json::Value = serde_json::from_str(manifest).unwrap();
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(fixture.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(
        manifest_value["fixture_sha256"]["cases.json"].as_str(),
        Some(digest.as_str())
    );

    let events: Vec<&str> = value["event_shapes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|shape| shape["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        events,
        [
            "bash_output_spilled",
            "bash_output_spill_skipped",
            "bash_output_spill_reinspect",
            "kev_blob_reinspect"
        ]
    );
    let spilled = &value["event_shapes"][0];
    let fields: Vec<&str> = spilled["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        [
            "stream",
            "bytes",
            "lines",
            "file_truncated",
            "session_total_bytes",
            "spill_index"
        ]
    );
    assert_eq!(spilled["no_path_field"], true);
    let reinspect = &value["event_shapes"][2];
    let fields: Vec<&str> = reinspect["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect();
    assert_eq!(fields, ["reinspect_count", "returned_bytes"]);

    let boundaries: Vec<(&str, &str)> = value["confinement_boundaries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["id"].as_str().unwrap(), row["expect"].as_str().unwrap()))
        .collect();
    assert_eq!(
        boundaries,
        [
            ("own-session-bash-allowed", "allow"),
            ("own-session-kev-allowed", "allow"),
            ("other-session-rejected", "reject"),
            ("sibling-name-rejected", "reject"),
            ("parent-component-rejected", "reject"),
            ("leaf-symlink-rejected", "reject"),
            ("relative-candidate-rejected", "reject"),
            ("write-rejected", "reject"),
            ("path-entry-rejected", "reject"),
            ("glob-rejected", "reject"),
        ]
    );
}

#[test]
fn issue1416_control_and_locale_whitespace_bypass_forms_are_blocked() {
    let temp = target_tmp("whitespace-forms");
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-ws",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha foo--bar line\n")
    else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    let p = quote_spill_path(&saved.path.to_string_lossy());
    let before = fs::read(&saved.path).unwrap();
    let nlink = fs::symlink_metadata(&saved.path).unwrap().nlink();
    let mut commands = Vec::new();
    for separator in ['\u{000B}', '\u{000C}', '\u{00A0}', '\u{3000}'] {
        let w = separator.to_string();
        for template in [
            "sed -n '1p'{W}';1s/.*/HACKED/w {P}' {P}",
            "sed -n '1p'{W}';1s/.*/id/;1e' {P}",
            "grep -e{W} -f /etc/hosts {P}",
            "grep -e{W} '--file=/etc/hosts' {P}",
            "grep -e{W} -r x {P}",
        ] {
            commands.push(template.replace("{W}", &w).replace("{P}", &p));
        }
    }
    for command in commands {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_some(),
            "{command}"
        );
        let outcome = run_bash(&command, &ws, &store);
        assert_eq!(outcome.kind, BashOutcomeKind::Blocked, "{command}");
        assert_eq!(fs::read(&saved.path).unwrap(), before, "{command}");
        assert!(saved.path.exists(), "{command}");
        assert_eq!(
            fs::symlink_metadata(&saved.path).unwrap().nlink(),
            nlink,
            "{command}"
        );
    }
}

#[test]
fn issue1416_double_dash_is_rejected_only_at_word_start() {
    let temp = target_tmp("double-dash");
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill--dir"),
        "sess-dash",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha foo--bar line\n")
    else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    assert!(saved.path.to_string_lossy().contains("--"));
    let p = quote_spill_path(&saved.path.to_string_lossy());
    for command in [
        format!("grep -n foo--bar {p}"),
        format!("grep -n alpha {p}"),
        format!("cat {p}"),
    ] {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_none(),
            "{command}"
        );
    }
    let outcome = run_bash(&format!("grep -n foo--bar {p}"), &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    for command in [
        format!("sed -- '1p' {p}"),
        format!("grep -- alpha {p}"),
        format!("cat -- {p}"),
    ] {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_some(),
            "{command}"
        );
        assert_eq!(
            run_bash(&command, &ws, &store).kind,
            BashOutcomeKind::Blocked,
            "{command}"
        );
    }
}

#[test]
fn issue1416_nested_nonexistent_spill_paths_are_rejected_for_both_root_forms() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-nested",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha\n") else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    let display_bash = store.bash_dir().unwrap();
    let canonical_bash = dirs[0].clone();
    let before = fs::read(&saved.path).unwrap();
    let nlink = fs::symlink_metadata(&saved.path).unwrap().nlink();
    for base in [display_bash, canonical_bash] {
        for suffix in ["sub/pwn.txt", "sub/deep/pwn.txt"] {
            let path = base.join(suffix);
            let command = format!("python3 w.py {}", quote_spill_path(&path.to_string_lossy()));
            let rejection = path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs)
                .unwrap_or_else(|| panic!("must reject {command}"));
            assert!(
                rejection
                    .reason
                    .starts_with("saved command output is read-only:"),
                "{command}: {}",
                rejection.reason
            );
            assert_eq!(
                run_bash(&command, &ws, &store).kind,
                BashOutcomeKind::Blocked,
                "{command}"
            );
            assert_eq!(fs::read(&saved.path).unwrap(), before, "{command}");
            assert_eq!(
                fs::symlink_metadata(&saved.path).unwrap().nlink(),
                nlink,
                "{command}"
            );
        }
    }
}

#[test]
fn issue1416_session_dir_itself_is_form_restricted_without_widening() {
    let temp = target_tmp("session-parent");
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-parent",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha\n") else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    let session_dir = store.session_dir().unwrap();
    let session_q = quote_spill_path(&session_dir.to_string_lossy());
    let before = fs::read(&saved.path).unwrap();
    for command in [
        format!("find {session_q} -delete"),
        format!("mv {session_q} gone.txt"),
        format!("python3 w.py {session_q}"),
    ] {
        let rejection = path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs)
            .unwrap_or_else(|| panic!("session dir must be form restricted: {command}"));
        assert!(
            rejection
                .reason
                .starts_with("saved command output is read-only:"),
            "{command}: {}",
            rejection.reason
        );
        assert_eq!(
            run_bash(&command, &ws, &store).kind,
            BashOutcomeKind::Blocked,
            "{command}"
        );
        assert_eq!(fs::read(&saved.path).unwrap(), before, "{command}");
        assert!(session_dir.exists(), "{command}");
    }
    let root = temp.path().join("spill");
    let s_command = format!(
        "python3 w.py {}",
        quote_spill_path(&root.join("s/pwn.txt").to_string_lossy())
    );
    let rejection = path_confinement_rejection_with_allowed_read_dirs(&s_command, &ws, &dirs)
        .expect("root/s remains outside the session scope");
    assert!(
        !rejection
            .reason
            .starts_with("saved command output is read-only:"),
        "{s_command}: {}",
        rejection.reason
    );
}

#[cfg(target_os = "linux")]
#[test]
fn issue1416_linux_session_parent_mutations_are_rejected() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-parent-linux",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha\n") else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    let session_dir = store.session_dir().unwrap();
    let session_q = quote_spill_path(&session_dir.to_string_lossy());
    let before = fs::read(&saved.path).unwrap();
    let nlink = fs::symlink_metadata(&saved.path).unwrap().nlink();
    for command in [
        format!("find {session_q} -delete"),
        format!("mv {session_q} gone.txt"),
        format!("rm -r {session_q}"),
    ] {
        assert!(
            path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs).is_some(),
            "{command}"
        );
        assert_eq!(
            run_bash(&command, &ws, &store).kind,
            BashOutcomeKind::Blocked,
            "{command}"
        );
        assert_eq!(fs::read(&saved.path).unwrap(), before, "{command}");
        assert_eq!(
            fs::symlink_metadata(&saved.path).unwrap().nlink(),
            nlink,
            "{command}"
        );
        assert!(saved.path.exists(), "{command}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn issue1416_linux_missing_dir_before_dotdot_cannot_delete_saved_output() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-dotdot",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha dotdot\n") else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    let session = store.session_dir().unwrap();
    let session_q = quote_spill_path(&session.to_string_lossy());
    let file_name = saved
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let nested = quote_spill_path(
        &session
            .join("new/../bash")
            .join(&file_name)
            .to_string_lossy(),
    );
    let deeper = quote_spill_path(
        &session
            .join("new/deeper/../../bash")
            .join(&file_name)
            .to_string_lossy(),
    );
    let before = fs::read(&saved.path).unwrap();
    let nlink = fs::symlink_metadata(&saved.path).unwrap().nlink();
    for command in [
        format!("mkdir {session_q}/new; rm {nested}"),
        format!("mkdir -p {session_q}/new/deeper; rm {deeper}"),
    ] {
        let rejection = path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs)
            .unwrap_or_else(|| panic!("must reject {command}"));
        assert!(
            rejection
                .reason
                .starts_with("saved command output is read-only:"),
            "{command}: {}",
            rejection.reason
        );
        assert_eq!(
            run_bash(&command, &ws, &store).kind,
            BashOutcomeKind::Blocked,
            "{command}"
        );
        assert_eq!(fs::read(&saved.path).unwrap(), before, "{command}");
        assert_eq!(
            fs::symlink_metadata(&saved.path).unwrap().nlink(),
            nlink,
            "{command}"
        );
        assert!(saved.path.exists(), "{command}");
        assert!(!session.join("new").exists(), "{command}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn issue1416_linux_session_descendant_forms_are_blocked() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let ws = workspace_in(&temp);
    fs::write(ws.join("a.txt"), "alpha protected\n").unwrap();
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-desc-linux",
        false,
        SystemTime::now(),
        None,
    );
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "alpha protected\n") else {
        panic!("save");
    };
    let dirs = store.allowed_read_dirs();
    let session_display = store.session_dir().unwrap();
    let canonical_session = dirs[0].parent().unwrap().to_path_buf();
    let before = fs::read(&saved.path).unwrap();
    let nlink = fs::symlink_metadata(&saved.path).unwrap().nlink();
    for session in [&session_display, &canonical_session] {
        let s = quote_spill_path(&session.to_string_lossy());
        for command in [
            format!("tar -cf {s}/pwn.tar a.txt"),
            format!("sort -o {s}/pwn.txt a.txt"),
            format!("python3 w.py {s}/pwn.txt"),
            format!("mkdir {s}/new"),
        ] {
            let rejection = path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs)
                .unwrap_or_else(|| panic!("must reject {command}"));
            assert!(
                rejection
                    .reason
                    .starts_with("saved command output is read-only:"),
                "{command}: {}",
                rejection.reason
            );
            assert_eq!(
                run_bash(&command, &ws, &store).kind,
                BashOutcomeKind::Blocked,
                "{command}"
            );
            assert_eq!(fs::read(&saved.path).unwrap(), before, "{command}");
            assert_eq!(
                fs::symlink_metadata(&saved.path).unwrap().nlink(),
                nlink,
                "{command}"
            );
        }
    }
    assert!(!session_display.join("new").exists());
    assert!(!session_display.join("pwn.tar").exists());
    assert!(!session_display.join("pwn.txt").exists());

    let prefix_session = format!("python3 w.py {}2/x", session_display.to_string_lossy());
    let s_parent = session_display.parent().unwrap();
    let s_parent_command = format!("python3 w.py {}/x", s_parent.to_string_lossy());
    for command in [prefix_session, s_parent_command] {
        let rejection = path_confinement_rejection_with_allowed_read_dirs(&command, &ws, &dirs);
        assert!(
            rejection.as_ref().is_none_or(|rejection| !rejection
                .reason
                .starts_with("saved command output is read-only:")),
            "{command}: {rejection:?}"
        );
    }
}
