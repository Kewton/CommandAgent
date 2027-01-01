//! Issue #1635: which workspace files this execution created or changed.
//!
//! A run of a generic profile counts only those as its implementation. The
//! baseline is a content digest of the workspace, taken before the execution
//! writes, and it is kept with the paths the file tools wrote in the run's
//! record, beside its event stream. An execution is what follows the latest
//! `run_start` or `tui_command_start` of that stream, so the phases and
//! recovery segments of one execution share a baseline.
//!
//! When the execution changed a file that was already there, the files joined
//! to it by name count with it (`name_links`). A new file joins nothing.
//!
//! Without a usable baseline only the writes of the file tools count. Only a
//! command line session keeps a record.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::eval_events::terminal_report::read_events;
use crate::minimal_loop::loop_run::workspace_progress::path_is_excluded;
use crate::planner::profile::resolve_profile_runtime;
use crate::tui::boundary_shell::directive::follow_up_scope::snapshot::{
    SnapshotLimits, snapshot_workspace_for_follow_up_run,
};

const VERSION: u32 = 1;
/// Above the 4096 dirty entries of the progress snapshot, and far above a
/// source tree once generated directories are left out. Beyond either bound
/// the workspace is not compared at all.
const LIMITS: SnapshotLimits = SnapshotLimits {
    max_files: 20_000,
    max_total_bytes: 256 * 1024 * 1024,
};
const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// What the current execution changed.
#[derive(Debug, Clone, Default)]
pub(crate) struct RunChanges {
    pub(crate) files: BTreeSet<PathBuf>,
    /// Why the workspace could not be compared; only recorded writes count then.
    pub(crate) unmeasured: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Baseline {
    version: u32,
    /// Path to content digest; absent when the workspace was not measured.
    entries: Option<BTreeMap<String, String>>,
    reason: String,
    /// The run this one continues, when it was resumed.
    resumed_from: String,
    /// Writes of the segments of the resumed run.
    prior_writes: BTreeSet<String>,
    /// How long taking the baseline delayed the start.
    elapsed_ms: u64,
}

impl Baseline {
    fn unmeasured(reason: impl Into<String>) -> Self {
        Self {
            version: VERSION,
            reason: reason.into(),
            ..Self::default()
        }
    }
}

/// The record of one execution: the `ordinal`th of one event stream.
struct Record {
    events_path: PathBuf,
    ordinal: usize,
}

impl Record {
    fn baseline_path(&self) -> PathBuf {
        self.events_path
            .with_file_name(format!("run-attribution-{}.json", self.ordinal))
    }

    fn writes_path(&self) -> PathBuf {
        self.events_path
            .with_file_name(format!("run-attribution-{}.writes", self.ordinal))
    }

    fn baseline(&self) -> Baseline {
        let path = self.baseline_path();
        if !path.exists() {
            return Baseline::unmeasured("no baseline was taken for this run");
        }
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Baseline>(&bytes).ok())
            .filter(|baseline| baseline.version == VERSION)
            .unwrap_or_else(|| Baseline::unmeasured("the baseline of this run is unreadable"))
    }

    /// A line that cannot be read counts for nothing.
    fn writes(&self) -> BTreeSet<String> {
        std::fs::read_to_string(self.writes_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn save(&self, baseline: &Baseline) {
        let path = self.baseline_path();
        let Ok(bytes) = serde_json::to_vec(baseline) else {
            return;
        };
        if path
            .parent()
            .is_some_and(|parent| std::fs::create_dir_all(parent).is_err())
        {
            return;
        }
        // Without the file the run has no baseline, which counts less.
        let _ = std::fs::write(path, bytes);
    }
}

fn starts(event: &Value) -> bool {
    matches!(name(event), Some("run_start" | "tui_command_start"))
}

/// The current execution of the command line session: its record, its profile
/// and its events.
fn current() -> Option<(Record, String, Vec<Value>)> {
    let events_path = crate::tui::repl::run_exit::current_events_path()?;
    let mut events = read_events(Some(&events_path));
    let start = events.iter().rposition(starts)?;
    let record = Record {
        ordinal: events.iter().filter(|event| starts(event)).count(),
        events_path,
    };
    let profile = text(&events[start], "profile").to_string();
    let execution = events.split_off(start);
    Some((record, profile, execution))
}

fn name(event: &Value) -> Option<&str> {
    event.get("event").and_then(Value::as_str)
}

fn text<'a>(event: &'a Value, field: &str) -> &'a str {
    event.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn applies(profile: &str) -> bool {
    resolve_profile_runtime(profile).counts_only_run_changes()
}

/// Takes the baseline of this execution once, before it writes.
pub(crate) fn begin(config: &Config) {
    if !applies(&config.profile) {
        return;
    }
    let Some((record, _, execution)) = current() else {
        return;
    };
    if record.baseline_path().exists() {
        return;
    }
    let started = Instant::now();
    let resumed = execution
        .iter()
        .rev()
        .find(|event| name(event) == Some("resume_start"))
        .map(|event| text(event, "resumed_from"));
    let mut baseline = match resumed {
        Some(from) => carried(&config.workspace_root, &record, from),
        None => match digests(&config.workspace_root, &record.events_path) {
            Ok(entries) => Baseline {
                version: VERSION,
                entries: Some(entries),
                ..Baseline::default()
            },
            Err(error) => Baseline::unmeasured(error.to_string()),
        },
    };
    baseline.resumed_from = resumed.unwrap_or_default().to_string();
    baseline.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    record.save(&baseline);
}

/// The baseline of the run that `current` continues: that of the latest
/// execution the resumed run took one in.
fn carried(root: &Path, current: &Record, from: &str) -> Baseline {
    let same_stream = current
        .events_path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|run| run == from);
    let events_path = if same_stream {
        Some(current.events_path.clone())
    } else {
        crate::runtime_paths::run_read_dirs(root)
            .into_iter()
            .map(|runs| runs.join(from).join("events.jsonl"))
            .find(|path| path.is_file())
    };
    let Some(events_path) = events_path else {
        return Baseline::unmeasured("the resumed run has no record here");
    };
    let executions = if same_stream {
        current.ordinal - 1
    } else {
        let events = read_events(Some(&events_path));
        events.iter().filter(|event| starts(event)).count()
    };
    let Some(record) = (1..=executions)
        .rev()
        .map(|ordinal| Record {
            events_path: events_path.clone(),
            ordinal,
        })
        .find(|record| record.baseline_path().exists())
    else {
        return Baseline::unmeasured("the resumed run has no baseline");
    };
    let mut baseline = record.baseline();
    baseline.prior_writes.extend(record.writes());
    baseline
}

/// Records a successful write of the file tools.
pub(crate) fn record_write(config: &Config, path: &str) {
    if !applies(&config.profile) {
        return;
    }
    let Some((record, _, _)) = current() else {
        return;
    };
    let Ok(line) = serde_json::to_string(path) else {
        return;
    };
    // A write that is not recorded counts less, never more.
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(record.writes_path())
    {
        let _ = writeln!(file, "{line}");
    }
}

/// What the current execution changed under `root`, or `None` when this is not
/// an execution that counts only its own changes.
pub(crate) fn changed_by_run(root: &Path) -> Option<RunChanges> {
    let (record, profile, _) = current()?;
    if !applies(&profile) {
        return None;
    }
    let baseline = record.baseline();
    let mut writes = record.writes();
    writes.extend(baseline.prior_writes);
    let measured = match baseline.entries {
        Some(before) => digests(root, &record.events_path)
            .map(|now| (before, now))
            .map_err(|error| error.to_string()),
        None => Err(baseline.reason),
    };
    let (mut files, unmeasured) = match measured {
        Ok((before, now)) => {
            let mut changed = now
                .iter()
                .filter(|(path, digest)| before.get(*path) != Some(*digest))
                .map(|(path, _)| path.clone())
                .collect::<BTreeSet<_>>();
            // `git status` does not show ignored files, so a difference there
            // counts only when a file tool wrote it.
            let unwritten = changed.difference(&writes).collect::<Vec<_>>();
            for path in ignored(root, &unwritten) {
                changed.remove(&path);
            }
            let joined = joined_to_changed(root, &before, &now, &changed);
            changed.extend(joined);
            (changed, None)
        }
        Err(reason) => (writes, Some(reason)),
    };
    files.retain(|path| {
        !path_is_excluded(root, path)
            && crate::tools::sensitive_path::relative_path_rule(Path::new(path)).is_none()
    });
    Some(RunChanges {
        files: files.into_iter().map(PathBuf::from).collect(),
        unmeasured,
    })
}

/// The unchanged files that belong with an implementation the run changed.
fn joined_to_changed(
    root: &Path,
    before: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
    changed: &BTreeSet<String>,
) -> Vec<String> {
    let implementation = |path: &&String| {
        super::looks_like_source_or_test(path)
            && !super::looks_like_test_file(path)
            && !path.to_ascii_lowercase().ends_with(".md")
            && !path_is_excluded(root, path)
    };
    let seeds = changed
        .iter()
        .filter(|path| before.contains_key(*path))
        .filter(implementation)
        .cloned()
        .collect::<BTreeSet<_>>();
    if seeds.is_empty() {
        return Vec::new();
    }
    let mut candidates = now
        .keys()
        .filter(implementation)
        .cloned()
        .collect::<BTreeSet<_>>();
    loop {
        let joined = super::name_links::connected(root, &seeds, &candidates);
        // A built or generated file that Git ignores lends no evidence, and
        // joins nothing. Only the joined files are asked about.
        let unchanged = joined.difference(changed).collect::<Vec<_>>();
        let generated = ignored(root, &unchanged);
        if generated.is_empty() {
            return joined.into_iter().collect();
        }
        for path in generated {
            candidates.remove(&path);
        }
    }
}

/// Logs are never an implementation, and the product writes its own into the
/// workspace while a run works (a workflow keeps its events there).
const LOG_EXTENSIONS: &[&str] = &["jsonl", "log"];

fn is_log(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| LOG_EXTENSIONS.contains(&extension))
}

/// Content digests of the workspace. Credential files are left out without
/// being read, links are not followed, and no content is kept.
fn digests(root: &Path, events_path: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    let snapshot = snapshot_workspace_for_follow_up_run(root, Some(events_path), LIMITS)?;
    Ok(snapshot
        .entries
        .into_iter()
        .filter(|(path, entry)| !entry.sensitive && entry.kind != "dir" && !is_log(path))
        .map(|(path, entry)| {
            let digest = entry.sha256.or(entry.link_target).unwrap_or_default();
            (path, format!("{}:{digest}", entry.kind))
        })
        .collect())
}

fn ignored(root: &Path, paths: &[&String]) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }
    // One listing of what Git ignores below the root, however many paths are
    // asked about. Tracked files are never listed; outside Git nothing is.
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["--no-optional-locks", "ls-files", "--others", "--ignored"])
        .args(["--exclude-standard", "--directory", "-z"]);
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(outcome) = crate::bounded_process::run_with_timeout(&mut command, GIT_TIMEOUT) else {
        return Vec::new();
    };
    let listed = outcome
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect::<BTreeSet<_>>();
    paths
        .iter()
        .filter(|path| {
            // A folder is listed once, with a trailing slash; `./` is the
            // root itself.
            listed.contains(path.as_str())
                || listed.contains("./")
                || path
                    .match_indices('/')
                    .any(|(at, _)| listed.contains(&path[..=at]))
        })
        .map(|path| path.to_string())
        .collect()
}

/// Says that unchanged files already satisfy a request this run did not.
pub(super) fn note_already_satisfied(
    report: &mut super::RuntimeAcceptanceReport,
    without_attribution: impl FnOnce() -> super::RuntimeAcceptanceReport,
) {
    if !report.passed && without_attribution().passed {
        report.diagnostics.push(ALREADY_SATISFIED.to_string());
    }
}

const ALREADY_SATISFIED: &str = "request_already_satisfied: files that were there before this run, \
     and that it did not change, already satisfy these checks. The files this run created or \
     changed do not, so this run is not counted as implementing the request.";

/// Prints the sentence for the user when the report carries it: the failure
/// reasons that follow name missing evidence only.
pub(crate) fn warn_already_satisfied(diagnostics: &[String]) {
    if diagnostics.iter().any(|line| line == ALREADY_SATISFIED) {
        eprintln!("warning: {ALREADY_SATISFIED}");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use serde_json::json;

    use super::*;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::{ConversationMessage, ToolCall};
    use crate::tools::profile_tools::effects::config_for_test;
    use crate::tools::registry::ToolSpec;
    use crate::tui::repl::run_exit::SessionScope;

    const FORM: &str = r#"import { useState } from "react";

export default function Form() {
  const [items, setItems] = useState([]);
  const [text, setText] = useState("");
  return (
    <form onSubmit={(event) => { event.preventDefault(); setItems([...items, text]); }}>
      <input value={text} onChange={(event) => setText(event.target.value)} />
      <button type="submit">Add</button>
      <ul>{items.map((item) => <li key={item}>{item}</li>)}</ul>
    </form>
  );
}
"#;

    fn put(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn run_config(root: &Path, run: &str) -> Config {
        let mut config = config_for_test(root);
        config.profile = "generic".to_string();
        config.eval_events_path = Some(root.join(format!(".commandagent/runs/{run}/events.jsonl")));
        config
    }

    fn emit(config: &Config, event: Value) {
        crate::eval_events::emit(config.eval_events_path.as_deref(), event);
    }

    fn command(config: &Config) {
        emit(
            config,
            json!({ "event": "tui_command_start", "profile": config.profile }),
        );
        begin(config);
    }

    fn tool_write(config: &Config, rel: &str, content: &str) {
        put(&config.workspace_root, rel, content);
        record_write(config, rel);
    }

    fn changed(root: &Path) -> (Vec<String>, bool) {
        let changes = changed_by_run(root).expect("a generic execution");
        let files = changes.files.iter();
        (
            files.map(|path| path.display().to_string()).collect(),
            changes.unmeasured.is_some(),
        )
    }

    fn record(root: &Path, file: &str) -> PathBuf {
        root.join(".commandagent/runs/r1").join(file)
    }

    #[test]
    fn each_execution_counts_only_what_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, "src/Form.jsx", FORM);
        let config = run_config(root, "r1");
        let _scope = SessionScope::enter(&config);

        command(&config);
        tool_write(&config, "a.lua", "print(1)\n");
        put(root, "from_a_script.lua", "print(2)\n");
        let taken = std::fs::read(record(root, "run-attribution-1.json")).unwrap();
        // Written again with the same content: not a change.
        tool_write(&config, "same.lua", "print(0)\n");
        std::fs::remove_file(root.join("same.lua")).unwrap();
        put(root, "src/Form.jsx", FORM);
        // A later segment (phase, recovery) of the same execution.
        begin(&config);
        assert_eq!(
            std::fs::read(record(root, "run-attribution-1.json")).unwrap(),
            taken
        );
        assert_eq!(
            changed(root),
            (
                vec!["a.lua".to_string(), "from_a_script.lua".to_string()],
                false
            )
        );

        command(&config);
        assert_eq!(changed(root), (Vec::new(), false));
        tool_write(&config, "b.lua", "print(3)\n");
        assert_eq!(changed(root), (vec!["b.lua".to_string()], false));
    }

    fn resume(config: &Config, from: &str) {
        emit(
            config,
            json!({ "event": "tui_command_start", "profile": "generic" }),
        );
        emit(
            config,
            json!({ "event": "resume_start", "resumed_from": from }),
        );
        begin(config);
    }

    #[test]
    fn a_resumed_run_counts_with_the_baseline_of_the_run_it_continues() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, "src/Form.jsx", FORM);
        let first = run_config(root, "r1");
        {
            let _scope = SessionScope::enter(&first);
            command(&first);
            tool_write(&first, "a.lua", "print(1)\n");
        }

        let second = run_config(root, "r2");
        let _scope = SessionScope::enter(&second);
        resume(&second, "r1");
        tool_write(&second, "b.lua", "print(2)\n");

        assert_eq!(
            changed(root),
            (vec!["a.lua".to_string(), "b.lua".to_string()], false)
        );

        // Resumed again in the same stream.
        resume(&second, "r2");
        assert_eq!(
            changed(root),
            (vec!["a.lua".to_string(), "b.lua".to_string()], false)
        );
    }

    #[test]
    fn without_a_usable_baseline_only_recorded_writes_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, "src/Form.jsx", FORM);
        let config = run_config(root, "r1");
        let _scope = SessionScope::enter(&config);
        let only_the_write = (vec!["a.lua".to_string()], true);
        command(&config);
        tool_write(&config, "a.lua", "print(1)\n");
        put(root, "from_a_script.lua", "print(2)\n");
        let baseline = record(root, "run-attribution-1.json");
        let saved = std::fs::read_to_string(&baseline).unwrap();

        for broken in [
            "not json".to_string(),
            saved.replace("\"version\":1", "\"version\":0"),
        ] {
            std::fs::write(&baseline, broken).unwrap();
            assert_eq!(changed(root), only_the_write);
        }
        std::fs::remove_file(&baseline).unwrap();
        assert_eq!(changed(root), only_the_write);

        // Resuming a run with no record here.
        let second = run_config(root, "r2");
        let _scope = SessionScope::enter(&second);
        resume(&second, "gone");
        assert_eq!(changed(root), (Vec::new(), true));
    }

    #[test]
    fn a_workspace_over_the_limit_is_not_compared() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::File::create(root.join("huge.bin"))
            .unwrap()
            .set_len(LIMITS.max_total_bytes + 1)
            .unwrap();
        let config = run_config(root, "r1");
        let _scope = SessionScope::enter(&config);
        command(&config);
        put(root, "from_a_script.lua", "print(2)\n");

        assert_eq!(changed(root), (Vec::new(), true));
    }

    #[test]
    fn ignored_credential_generated_log_and_linked_files_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let outside = tempfile::tempdir().unwrap();
        put(outside.path(), "outside.lua", "print(0)\n");
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        put(root, ".gitignore", "ignored.lua\nwritten.lua\n");
        // Already uncommitted before the run.
        put(root, "src/Form.jsx", FORM);
        let config = run_config(root, "r1");
        let _scope = SessionScope::enter(&config);
        command(&config);
        put(root, "ignored.lua", "print(1)\n");
        tool_write(&config, "written.lua", "print(2)\n");
        tool_write(&config, ".env", "KEY=fake\n");
        put(root, "evidence/events.jsonl", "{}\n");
        put(root, "build.log", "ok\n");
        put(root, "node_modules/lib/index.js", "module.exports = 1;\n");
        put(root, "tool.lua", "print(3)\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path().join("outside.lua"), root.join("link.lua"))
            .unwrap();
        let (files, unmeasured) = changed(root);

        let mut expected = vec!["tool.lua".to_string(), "written.lua".to_string()];
        #[cfg(unix)]
        expected.insert(0, "link.lua".to_string());
        assert_eq!((files, unmeasured), (expected, false));
        let baseline = std::fs::read_to_string(record(root, "run-attribution-1.json")).unwrap();
        assert!(!baseline.contains("KEY=fake"), "{baseline}");
    }

    #[test]
    fn a_changed_file_joins_what_names_it_but_no_new_or_ignored_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(git.success());
        put(root, ".gitignore", "dist/\n");
        put(
            root,
            "index.html",
            "<script src=\"app.js\"></script>\n<script src=\"dist/built.js\"></script>\n",
        );
        put(root, "app.js", "const items = [];\n");
        put(root, "dist/built.js", "const built = 1;\n");
        put(root, "other.js", "const other = 1;\n");
        let config = run_config(root, "r1");
        let _scope = SessionScope::enter(&config);
        command(&config);
        // A new file does not bring in the page it names.
        put(root, "stub.js", "// see index.html\n");
        assert_eq!(changed(root).0, ["stub.js"]);

        put(root, "app.js", "const items = [1];\n");
        assert_eq!(changed(root).0, ["app.js", "index.html", "stub.js"]);
    }

    #[test]
    fn other_profiles_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config = run_config(root, "r1");
        config.profile = "python-cli".to_string();
        let _scope = SessionScope::enter(&config);
        command(&config);
        tool_write(&config, "a.py", "print(1)\n");

        assert!(changed_by_run(root).is_none());
        assert!(!record(root, "run-attribution-1.json").exists());
    }

    #[derive(Clone)]
    struct Scripted(VecDeque<AssistantReply>);

    impl ChatClient for Scripted {
        fn label(&self) -> &str {
            "run-attribution"
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(self
                .0
                .pop_front()
                .unwrap_or_else(|| AssistantReply::text("done")))
        }
    }

    const TODO: &str = r#"local items = {}
while true do
  io.write("add <text> or quit> ")
  local line = io.read()
  if not line or line == "quit" then break end
  table.insert(items, line)
  for index, item in ipairs(items) do print(index .. ". " .. item) end
end
"#;

    /// The acceptance table of Issue #1635 through the REPL's `/plan-run`: what
    /// the folder held and what the command did.
    #[test]
    fn repl_plan_run_succeeds_only_on_what_the_command_built_or_changed() {
        const COUNTER: &str = r#"import { useState } from "react";

export default function Counter() {
  const [count, setCount] = useState(0);
  return <button onClick={() => setCount(count + 1)}>{count}</button>;
}
"#;
        const PYTHON: &str = "import sys\n\nprint(len(sys.stdin.read().split()))\n";
        const PYTHON_TODO: &str = "items = []\nwhile True:\n    line = input(\"add <text> or quit> \")\n    if line == \"quit\":\n        break\n    items.append(line)\n    for index, item in enumerate(items):\n        print(index, item)\n";
        let changed_form = FORM.replace(
            "<li key={item}>{item}</li>",
            "<li key={item}>{item}<button onClick={() => setItems([])}>Clear</button></li>",
        );
        let changed_counter = FORM.replace("Form", "Counter");
        let existing = [
            None,
            Some(("src/Form.jsx", FORM, changed_form.as_str())),
            Some(("src/Counter.jsx", COUNTER, changed_counter.as_str())),
            Some(("tool.py", PYTHON, PYTHON_TODO)),
        ];
        for held in existing {
            let nothing: &[(&str, &str)] = &[];
            let mut actions = vec![
                (nothing, false),
                (&[("NOTES.md", "# Notes\n")][..], false),
                (&[("todo.lua", "-- not implemented\n")][..], false),
                (&[("todo.lua", TODO)][..], true),
            ];
            let change = held.map(|(path, _, changed)| [(path, changed)]);
            if let Some(change) = &change {
                actions.push((&change[..], true));
            }
            for (writes, succeeds) in actions {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                put(root, "README.md", "# project\n");
                if let Some((path, content, _)) = held {
                    put(root, path, content);
                }
                let mut config = run_config(root, "r1");
                config.max_iterations = 8;
                let _scope = SessionScope::enter(&config);
                let result = repl_plan_run(&config, writes);
                let row = (held.map(|(path, ..)| path), writes, result);
                assert_eq!(row.2.is_ok(), succeeds, "{row:?}");
            }
        }
    }

    /// One REPL `/plan-run` in which the model writes `writes`.
    fn repl_plan_run(config: &Config, writes: &[(&str, &str)]) -> anyhow::Result<String> {
        let paths = writes.iter().map(|(path, _)| *path).collect::<Vec<_>>();
        let plan = json!({
            "goal": "Create a todo list app in Lua",
            "steps": [{
                "id": "build-app",
                "kind": "implement",
                "expected_result": "pass",
                "instruction": "Build the app",
                "expected_paths": if paths.is_empty() { vec!["README.md"] } else { paths },
                "verify": [],
            }]
        });
        let calls = if writes.is_empty() {
            vec![ToolCall::new("Read", json!({ "path": "README.md" }))]
        } else {
            writes
                .iter()
                .map(|(path, content)| {
                    ToolCall::new("Write", json!({ "path": path, "content": content }))
                })
                .collect()
        };
        let mut planner = Scripted(VecDeque::from([AssistantReply::text(plan.to_string())]));
        let mut execution = Scripted(VecDeque::from([AssistantReply {
            content: String::new(),
            tool_calls: calls,
            prompt_tokens: None,
            completion_tokens: None,
        }]));
        crate::tui::slash::handle_command(
            "/plan-run Create a todo list app in Lua",
            config,
            &mut planner,
            &mut execution,
            &crate::tui::NOOP_UI,
        )
    }

    #[test]
    fn repl_commands_are_judged_by_what_each_one_changed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, "README.md", "# project\n");
        put(root, "src/Form.jsx", FORM);
        let mut config = run_config(root, "r1");
        config.max_iterations = 8;
        let _scope = SessionScope::enter(&config);

        let untouched = repl_plan_run(&config, &[]).unwrap_err().to_string();
        assert!(
            untouched.contains("user_input_handler_evidence"),
            "{untouched}"
        );
        let note = repl_plan_run(&config, &[("NOTES.md", "# Notes\n")]).unwrap_err();
        assert!(
            note.to_string().contains("user_input_handler_evidence"),
            "{note}"
        );
        repl_plan_run(&config, &[("todo.lua", TODO)]).unwrap();
        // The program of the previous command is not this command's work.
        let after = repl_plan_run(&config, &[]).unwrap_err().to_string();
        assert!(after.contains("user_input_handler_evidence"), "{after}");
    }

    #[test]
    fn nothing_is_recorded_outside_a_command_line_session() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config = run_config(root, "r1");
        command(&config);
        tool_write(&config, "a.lua", "print(1)\n");

        assert!(changed_by_run(root).is_none());
        assert!(!record(root, "run-attribution-1.json").exists());
        assert!(!record(root, "run-attribution-1.writes").exists());
    }
}
