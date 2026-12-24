use super::*;

pub fn save_ultra_plan(root: &Path, plan: &UltraPlan) -> anyhow::Result<PathBuf> {
    let dir = crate::runtime_paths::plans_dir(root);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("ultra-plan-{}.yaml", uuid::Uuid::now_v7()));
    let rendered = crate::planner::plan::render_editable_ultra_plan(plan);
    let rendered = crate::planner::runner::refuse_saved_plan(root, &rendered)?;
    std::fs::write(&path, rendered)?;
    Ok(path)
}

pub fn run_ultra_plan_file(
    planner: &mut dyn ChatClient,
    execution: &mut dyn ChatClient,
    path: &Path,
    config: &Config,
) -> anyhow::Result<String> {
    run_ultra_plan_file_with_ui(planner, execution, path, config, &NOOP_UI)
}

pub fn run_ultra_plan_file_with_ui(
    planner: &mut dyn ChatClient,
    execution: &mut dyn ChatClient,
    path: &Path,
    config: &Config,
    ui: &dyn InteractionUi,
) -> anyhow::Result<String> {
    let path = resolve_plan_file_path(&config.workspace_root, path)?;
    let text = std::fs::read_to_string(path)?;
    let confirmed_continuation =
        crate::planner::ultra_plan::parse_confirmed_continuation_mark(&text);
    let mut plan = parse_ultra_plan(&text)?;
    config.apply_intent_override(&mut plan.intent);
    crate::planner::runner::refuse_saved_plan_run(&config.workspace_root, &text)?;
    let _follow_up_continuation =
        crate::planner::ultra_plan::follow_up_continuation::FollowUpContinuationGuard::enter(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            confirmed_continuation,
        );
    super::run_ultra_plan_with_ui(planner, execution, &plan, config, ui)
}
