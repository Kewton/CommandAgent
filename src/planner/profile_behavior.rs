use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::minimal_loop::evidence::run_attribution::{self, RunChanges};
use crate::planner::profile::{DomainProfile, ProfileBehaviorProbeReport, ProfileId};
use crate::planner::required_checks::{RequiredChecks, default_required_checks};

/// Per-probe run context. The run key identifies the current run's run_start
/// event; mid-run verifiers pass the default (no freeze, no key).
#[derive(Debug, Clone, Default)]
pub struct BehaviorProbeContext {
    pub run_key: Option<String>,
    pub freeze_binding: bool,
    pub recovery: bool,
    pub events_path: Option<PathBuf>,
}

/// The workspace sources acceptance reads for a run of one profile.
#[derive(Debug, Clone, Default)]
pub(crate) struct AcceptanceSources {
    /// Sources that may count as the implementation.
    pub(crate) counted: BTreeSet<PathBuf>,
    /// Sources of another application sharing the folder; acceptance does not
    /// read them.
    pub(crate) ignored: BTreeSet<PathBuf>,
    /// The run's program is not that application, so its App Router rules,
    /// package script and diagnostics say nothing about this run.
    separate_program: bool,
    /// What the run created or changed, when only that is its implementation.
    changes: Option<RunChanges>,
}

impl AcceptanceSources {
    /// The Next.js rule: what the App Router reaches, or every source when
    /// there is no App Router.
    pub(crate) fn route_bound(root: &Path) -> Self {
        Self {
            counted: crate::minimal_loop::import_scan::nextjs_route_bound_closure(root),
            ..Self::default()
        }
    }

    /// Selects the rule of the run's profile. `required_paths` are the run's
    /// own files wherever they are.
    pub(crate) fn for_run(
        runtime: &dyn ProfileRuntime,
        root: &Path,
        required_paths: &[String],
    ) -> Self {
        if runtime.counts_only_run_changes()
            && let Some(changes) = run_attribution::changed_by_run(root)
        {
            return Self::run_changes(root, changes);
        }
        if !runtime.is_separate_from_web_application() {
            return Self::route_bound(root);
        }
        let mut ignored = crate::minimal_loop::import_scan::nextjs_application_only_sources(
            root,
            crate::minimal_loop::evidence::looks_like_test_file,
        );
        for path in required_paths {
            ignored.remove(&crate::minimal_loop::import_scan::normalize_pathbuf(
                Path::new(path),
            ));
        }
        let counted = crate::minimal_loop::import_scan::all_route_source_files(root)
            .difference(&ignored)
            .cloned()
            .collect();
        Self {
            counted,
            ignored,
            separate_program: true,
            changes: None,
        }
    }

    /// The run's own files, without a component no App Router route reaches.
    fn run_changes(root: &Path, changes: RunChanges) -> Self {
        let reached = crate::minimal_loop::import_scan::nextjs_route_bound_closure(root);
        let component = |rel: &PathBuf| {
            rel.extension()
                .is_some_and(|ext| ext == "tsx" || ext == "jsx")
        };
        Self {
            counted: changes
                .files
                .iter()
                .filter(|rel| !component(rel) || reached.contains(*rel))
                .cloned()
                .collect(),
            changes: Some(changes),
            ..Self::default()
        }
    }

    /// Whether only the run's own changes count.
    pub(crate) fn attributed(&self) -> bool {
        self.changes.is_some()
    }

    /// A source the run neither created nor changed.
    pub(crate) fn unchanged(&self, rel: &str) -> bool {
        self.changes
            .as_ref()
            .is_some_and(|changes| !changes.files.contains(Path::new(rel)))
    }

    /// Whether `package.json` declares a `next build` script for this run.
    pub(crate) fn next_build(&self, package_json: Option<&str>) -> bool {
        if self.separate_program {
            return false;
        }
        let Some(package_json) = package_json else {
            return false;
        };
        let Ok(package): Result<serde_json::Value, _> = serde_json::from_str(package_json) else {
            return false;
        };
        package
            .get("scripts")
            .and_then(serde_json::Value::as_object)
            .and_then(|scripts| scripts.get("build"))
            .and_then(serde_json::Value::as_str)
            == Some("next build")
    }

    /// Where to ask for an implementation when no file suggests a path.
    pub(crate) fn repair_path(&self, has_package_json: bool) -> String {
        if has_package_json && !self.separate_program {
            "src/app/page.tsx".to_string()
        } else {
            "src/main.rs".to_string()
        }
    }

    /// Source diagnostics that go into the acceptance report of this run.
    pub(crate) fn diagnostics(&self, root: &Path) -> Vec<String> {
        if self.separate_program {
            return Vec::new();
        }
        let unmeasured = self
            .changes
            .as_ref()
            .and_then(|changes| changes.unmeasured.as_ref())
            .map(|reason| {
                format!(
                    "workspace_changes_unmeasured: {reason}; only files written by the file tools count"
                )
            });
        crate::minimal_loop::import_scan::route_bound_unattached_ref_diagnostics(
            root,
            crate::planner::profile::resolve_profile_runtime("nextjs"),
        )
        .into_iter()
        .map(|diagnostic| diagnostic.diagnostic)
        .chain(unmeasured)
        .collect()
    }
}

/// Typed runtime surface derived from the E-5b dispatch inventory.
///
/// The responsibility mapping in
/// `workspace/management/runs/e5b-dispatch-audit.md` is:
///
/// - acceptance runtime -> `DomainProfile::{verify_final, verify_invariant,
///   infer_required_capabilities, infer_required_evidence,
///   infer_required_obligations, completion_contract_required}`;
/// - repair boundary -> `DomainProfile::{repair_prompt, deterministic_repair,
///   post_step_repair, evidence_repair_target_paths, hook_snapshot_targets}`;
/// - preset selection -> `DomainProfile::{deterministic_step_plan,
///   preset_ultra_plan, expected_scaffold_paths, setup_scaffold_paths}`;
/// - guidance injection -> `DomainProfile::{guidance, runtime_contract,
///   generation_rules, quality_expectations, interaction_repair_guidance}`;
/// - probe selection -> `DomainProfile::{behavior_probe, build_oracle,
///   dependency_ready, dependency_setup_requirement, parse_compile_errors}`.
///
/// Batch 0 establishes only the typed identity and registry boundary. Existing
/// string dispatch remains in place until its responsibility batch migrates;
/// inherited methods are the implementation surface, not adapter completion.
pub trait ProfileRuntime: DomainProfile {
    fn profile_id(&self) -> ProfileId;

    fn required_checks(&self, intent: &str, request: &str) -> RequiredChecks {
        default_required_checks(self.profile_id().as_str(), intent, request)
    }

    fn required_capabilities(&self, goal: &str) -> Vec<String> {
        self.infer_required_capabilities(goal)
    }

    fn required_evidence(&self, goal: &str, required_capabilities: &[String]) -> Vec<String> {
        let mut evidence = self.infer_required_evidence(goal, required_capabilities);
        for capability in required_capabilities {
            for required in
                crate::minimal_loop::evidence::required_evidence_for_capability(capability)
            {
                if !evidence.contains(&required) {
                    evidence.push(required);
                }
            }
        }
        evidence
    }

    fn required_obligations(
        &self,
        profile_id: &ProfileId,
        goal: &str,
        required_capabilities: &[String],
    ) -> Vec<String> {
        let obligations = self.infer_required_obligations(goal, required_capabilities);
        if !obligations.is_empty() {
            return obligations;
        }
        let app_profile = matches!(profile_id, ProfileId::Web | ProfileId::Vite);
        if app_profile
            && (crate::planner::signals::contains_app_like_token(goal)
                || !required_capabilities.is_empty())
        {
            return vec!["implementation".to_string()];
        }
        if required_capabilities.iter().any(|capability| {
            matches!(
                capability.as_str(),
                "implementation"
                    | "entrypoint"
                    | "input_output_contract"
                    | "player_control"
                    | "stateful_interaction"
                    | "user_input_or_action"
                    | "visible_state_change"
                    | "persistence"
                    | "adversary_or_challenge"
                    | "progression_or_score"
                    | "failure_or_collision_rule"
            )
        }) {
            return vec!["implementation".to_string()];
        }
        Vec::new()
    }

    fn requires_completion_contract(
        &self,
        profile_id: &ProfileId,
        goal: &str,
        required_capabilities: &[String],
    ) -> bool {
        if self.completion_contract_required(goal, required_capabilities) {
            return true;
        }
        let web_or_app_profile = matches!(
            profile_id,
            ProfileId::Vite | ProfileId::React | ProfileId::Web
        );
        let interactive_goal = crate::planner::signals::contains_app_like_token(goal)
            || crate::planner::signals::contains_browser_probe_token(goal)
            || crate::planner::signals::contains_canvas_token(goal);
        let interactive_capability = required_capabilities.iter().any(|capability| {
            matches!(
                capability.as_str(),
                "stateful_interaction"
                    | "start_or_restart_flow"
                    | "player_control"
                    | "adversary_or_challenge"
                    | "progression_or_score"
                    | "failure_or_collision_rule"
                    | "persistence"
                    | "browser_interaction"
                    | "playable_ui"
            )
        });
        interactive_capability || (web_or_app_profile && interactive_goal)
    }

    fn interactive_app_capabilities(&self, profile_id: &ProfileId) -> Vec<String> {
        if matches!(
            profile_id,
            ProfileId::Nextjs | ProfileId::React | ProfileId::Vite | ProfileId::Web
        ) {
            vec![
                "stateful_interaction".to_string(),
                "user_input_or_action".to_string(),
                "visible_state_change".to_string(),
            ]
        } else {
            Vec::new()
        }
    }

    fn browser_release_gate_profile(&self) -> bool {
        false
    }

    fn invariant_expected_paths(&self, root: &Path, paths: Vec<String>) -> Vec<String> {
        self.filter_invariant_expected_paths(root, paths)
    }

    fn invariant_setup_paths(&self, root: &Path) -> Vec<String> {
        self.setup_scaffold_paths(root)
    }

    fn verify_phase_invariant(
        &self,
        root: &Path,
        goal: &str,
        snapshot: &crate::planner::profile::ProfileSnapshot,
    ) -> crate::planner::verify::VerificationReport {
        let snapshot_report = self.after_phase(root, snapshot);
        if !snapshot_report.is_pass() {
            return snapshot_report;
        }
        self.verify_invariant(root, goal, snapshot)
    }

    fn assurance_for_completion(
        &self,
        _profile_id: &ProfileId,
        _required_capabilities: &[String],
    ) -> (&'static str, &'static str) {
        ("full", "")
    }

    fn apply_completion_snapshot(
        &self,
        _profile_id: &ProfileId,
        _root: &Path,
        snapshot: &mut crate::eval_events::CompletionSnapshot,
    ) {
        crate::completion_metadata::apply_full_snapshot(snapshot);
    }

    fn apply_config_completion_snapshot(
        &self,
        profile_id: &ProfileId,
        config: &crate::config::Config,
        snapshot: &mut crate::eval_events::CompletionSnapshot,
    ) {
        self.apply_completion_snapshot(profile_id, &config.workspace_root, snapshot);
    }

    fn apply_completion_projection(
        &self,
        _profile_id: &ProfileId,
        _root: &Path,
        _projection: &mut crate::eval_events::CompletionProjection,
    ) {
    }

    fn apply_config_completion_projection(
        &self,
        profile_id: &ProfileId,
        config: &crate::config::Config,
        projection: &mut crate::eval_events::CompletionProjection,
    ) {
        self.apply_completion_projection(profile_id, &config.workspace_root, projection);
    }

    fn before_final_check(&self, _profile_id: &ProfileId, _config: &crate::config::Config) {}

    /// Artifact paths declared by this profile that the final-acceptance
    /// repair before/after snapshot must track (for example README/USAGE).
    fn final_acceptance_artifact_repair_paths(&self, _profile_id: &ProfileId) -> Vec<String> {
        Vec::new()
    }

    fn default_requested_port(&self) -> Option<u16> {
        None
    }

    fn route_bound_closure(&self, root: &Path) -> std::collections::BTreeSet<std::path::PathBuf> {
        crate::minimal_loop::import_scan::all_route_source_files(root)
    }

    /// True when a run of this profile never builds the Next.js application
    /// that may share its folder, so acceptance leaves that application out.
    /// Other profiles keep the Next.js rule.
    fn is_separate_from_web_application(&self) -> bool {
        false
    }

    /// The profile says nothing about which files a run is for, so only what
    /// the run created or changed is its implementation (Issue #1635).
    fn counts_only_run_changes(&self) -> bool {
        false
    }

    fn run_behavior_probe(
        &self,
        _profile_id: &ProfileId,
        root: &Path,
        goal: &str,
        required_capabilities: &[String],
        offline: bool,
        _context: &BehaviorProbeContext,
    ) -> anyhow::Result<ProfileBehaviorProbeReport> {
        self.behavior_probe(root, goal, required_capabilities, offline)
    }

    fn plan_final_behavior_probe_required(&self, _profile_id: &ProfileId) -> bool {
        false
    }

    /// Static repair-prompt lines evaluated before runtime acceptance passes.
    fn early_static_repair_guidance(&self, _root: &Path) -> Vec<String> {
        Vec::new()
    }

    fn run_final_testimony_check(
        &self,
        _root: &Path,
        _browser_readiness_path: Option<&str>,
        _interaction_evidence_path: Option<&str>,
    ) -> anyhow::Result<Option<ProfileBehaviorProbeReport>> {
        Ok(None)
    }

    fn run_final_testimony_check_from_values(
        &self,
        _root: &Path,
        _browser_readiness: Option<(&serde_json::Value, &str)>,
        _interaction_evidence: Option<(&serde_json::Value, &str)>,
    ) -> anyhow::Result<Option<ProfileBehaviorProbeReport>> {
        Ok(None)
    }

    fn canonicalize_create_plan(
        &self,
        _plan: &mut crate::planner::step_plan::StepPlan,
        _create_intent: bool,
        _terminal_plan: bool,
        _eval_events_path: Option<&Path>,
    ) -> usize {
        0
    }

    fn bind_empty_fix_verify_steps(
        &self,
        _plan: &mut crate::planner::step_plan::StepPlan,
        _phase_label: Option<&str>,
        _eval_events_path: Option<&Path>,
    ) -> usize {
        0
    }

    fn convert_preset_phase_setup_steps(
        &self,
        _plan: &mut crate::planner::step_plan::StepPlan,
        _root: &Path,
        _goal: &str,
        _phase_scope: Option<(&str, bool)>,
        _preset_phase: bool,
        _eval_events_path: Option<&Path>,
    ) -> usize {
        0
    }

    fn runtime_step_with_profile_checks(
        &self,
        _root: &Path,
        _goal: &str,
        step: &crate::planner::step_plan::PlanStep,
        _phase_id: Option<&str>,
        _eval_events_path: Option<&Path>,
    ) -> (crate::planner::step_plan::PlanStep, bool) {
        (step.clone(), false)
    }

    fn pre_satisfied_verify_first(
        &self,
        _root: &Path,
        _step: &crate::planner::step_plan::PlanStep,
    ) -> Option<bool> {
        None
    }

    fn step_short_circuit_precheck_applicable(
        &self,
        step: &crate::planner::step_plan::PlanStep,
    ) -> bool {
        crate::planner::setup_step_policy::profile_independent_short_circuit_precheck(step)
    }

    fn fallback_setup_plan(
        &self,
        _root: &Path,
        _goal: &str,
    ) -> Option<crate::planner::step_plan::StepPlan> {
        None
    }

    fn default_plan_preset(
        &self,
        _intent: Option<crate::planner::adjudication::contract::IntentId>,
    ) -> Option<(crate::config::PlanPreset, &'static str)> {
        None
    }

    fn inject_step_material(
        &self,
        _config: &crate::config::Config,
        _step: &mut crate::planner::step_plan::PlanStep,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn synthesizes_fix_plan(&self) -> bool {
        false
    }

    fn synthesizes_investigation_plan(&self) -> bool {
        false
    }

    fn synthesizes_create_plan(&self) -> bool {
        false
    }

    fn enforce_nextjs_plan_shape(&self) -> bool {
        false
    }

    fn dependency_reconciliation_requirement(
        &self,
        root: &Path,
        profile_id: &ProfileId,
        manifest_changed: bool,
        reason: &str,
        authority: crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority,
    ) -> Option<crate::minimal_loop::dependency_setup::NodeDependencySetupRequirement> {
        if crate::minimal_loop::dependency_setup::package_json_declares_dependencies(root)
            && (manifest_changed
                || !crate::minimal_loop::dependency_setup::node_declared_dependencies_ready(root))
        {
            Some(
                crate::minimal_loop::dependency_setup::requirement_for_node_declared_dependencies(
                    root,
                    Some(profile_id.as_str()),
                    reason,
                    authority,
                ),
            )
        } else {
            None
        }
    }

    fn release_recovery_verify_commands(
        &self,
        _reasons: &[String],
        _probe_infrastructure_failure: bool,
    ) -> Vec<String> {
        vec!["rerun deterministic acceptance checks for the original goal".to_string()]
    }

    fn filter_invariant_expected_paths(&self, _root: &Path, paths: Vec<String>) -> Vec<String> {
        paths
    }

    fn invariant_relevant_paths(&self, _root: &Path, _reason: &str) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    fn styling_choice_rule(&self) -> &'static str {
        ""
    }

    fn route_bound_constraint(&self) -> &'static str {
        ""
    }

    fn is_entrypoint_scaffold_path(&self, _path: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod issue1634_tests {
    use clap::Parser;

    use crate::planner::ultra_plan::UltraPlan;

    /// Recovery and phase acceptance read the plan's profile too.
    #[test]
    fn recovery_acceptance_reads_the_program_of_the_plan_profile() {
        let dir = tempfile::tempdir().unwrap();
        let write = |rel: &str, content: &str| {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(
            "src/app/page.tsx",
            "export default function Page() {\n  return <main>hello</main>;\n}\n",
        );
        let config = crate::config::Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--profile",
            "python-cli",
        ]))
        .unwrap();
        let plan = |profile: &str| UltraPlan {
            goal: "Create a deterministic command line tool".to_string(),
            profile: profile.to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: Vec::new(),
        };
        let missing = |profile: &str| {
            crate::planner::runner::recovery_acceptance::runtime_acceptance_report(
                &plan(profile),
                &config,
            )
            .unwrap()
            .missing_evidence
            .contains(&"implementation_artifact".to_string())
        };

        assert!(missing("python-cli"));
        write("src/app/main.py", "print('ready')\n");
        assert!(!missing("python-cli"));
    }

    /// A script another program imports is not dropped for being reachable
    /// from a page too; a test of the application is not another program.
    #[test]
    fn a_script_shared_with_another_program_is_not_the_application_alone() {
        let dir = tempfile::tempdir().unwrap();
        let write = |rel: &str, content: &str| {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write("web/package.json", "{\"dependencies\":{\"next\":\"15\"}}\n");
        write(
            "web/src/app/page.tsx",
            "import { format } from \"@/lib/format\";\nimport { view } from \"@/lib/view\";\n",
        );
        write("web/src/lib/format.ts", "export const format = 1;\n");
        write("web/src/lib/view.ts", "export const view = 1;\n");
        write(
            "web/src/lib/view.test.ts",
            "import { view } from \"./view\";\n",
        );
        write(
            "tools/print.mjs",
            "import { format } from \"../web/src/lib/format\";\n",
        );
        write("pipeline/main.py", "print('ready')\n");

        let sources = super::AcceptanceSources::for_run(
            crate::planner::profile::resolve_profile_runtime("data"),
            dir.path(),
            &[],
        );
        let counted = |rel: &str| sources.counted.contains(std::path::Path::new(rel));

        assert!(counted("web/src/lib/format.ts"), "{sources:?}");
        assert!(counted("tools/print.mjs"), "{sources:?}");
        assert!(counted("pipeline/main.py"), "{sources:?}");
        assert!(!counted("web/src/lib/view.ts"), "{sources:?}");
        assert!(!counted("web/src/app/page.tsx"), "{sources:?}");
    }

    /// The package script and the default repair path of a Next.js project
    /// belong to that application, not to a separate program.
    #[test]
    fn a_separate_program_ignores_the_application_package_script() {
        let dir = tempfile::tempdir().unwrap();
        let package = Some(r#"{"scripts":{"build":"next build"}}"#);
        let sources = |profile: &str| {
            super::AcceptanceSources::for_run(
                crate::planner::profile::resolve_profile_runtime(profile),
                dir.path(),
                &[],
            )
        };

        for profile in ["nextjs", "generic"] {
            assert!(sources(profile).next_build(package), "{profile}");
            assert_eq!(sources(profile).repair_path(true), "src/app/page.tsx");
        }
        for profile in ["python-cli", "data", "ingest"] {
            assert!(!sources(profile).next_build(package), "{profile}");
            assert_eq!(sources(profile).repair_path(true), "src/main.rs");
        }
    }
}
