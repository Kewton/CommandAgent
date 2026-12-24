use crate::config::Config;
use crate::planner::ultra_plan::UltraPlan;
use crate::providers::ChatClient;
use crate::tui::NOOP_UI;

pub fn generate_ultra_plan(
    client: &mut dyn ChatClient,
    goal: &str,
    config: &Config,
) -> anyhow::Result<UltraPlan> {
    super::generate_ultra_plan_with_ui(client, goal, config, &NOOP_UI)
}
