use serde::{Deserialize, Serialize};

use crate::planner::plan_yaml_extract::extract_yaml;

#[path = "runner/phase/follow_up_continuation.rs"]
pub(crate) mod follow_up_continuation;

/// Issue #1561: the header key a gate-3 modification plan carries before `goal:`.
pub const CONFIRMED_CONTINUATION_HEADER: &str = "follow_up_confirmed_continuation";

/// Issue #1561: whether the plan text's header (the lines before `goal:`) marks a
/// confirmed continuation. Only the header is read; a mark anywhere else is ignored.
pub fn parse_confirmed_continuation_mark(text: &str) -> bool {
    for raw in extract_yaml(text).lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("goal:") {
            return false;
        }
        if let Some(rest) = trimmed.strip_prefix(CONFIRMED_CONTINUATION_HEADER)
            && let Some(value) = rest.trim_start().strip_prefix(':')
            && matches!(unquote(value.trim()).as_str(), "1" | "true")
        {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UltraPlan {
    pub goal: String,
    pub profile: String,
    pub style: String,
    pub intent: String,
    pub phases: Vec<UltraPhase>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UltraPhase {
    pub id: String,
    pub prompt: String,
}

impl UltraPlan {
    pub fn deterministic(goal: &str, profile: &str, style: &str, intent: &str) -> Self {
        Self {
            goal: goal.to_string(),
            profile: profile.to_string(),
            style: style.to_string(),
            intent: intent.to_string(),
            phases: vec![
                UltraPhase {
                    id: "scaffold".to_string(),
                    prompt: format!("Scaffold the project for: {goal}"),
                },
                UltraPhase {
                    id: "implement".to_string(),
                    prompt: format!("Implement the main behavior for: {goal}"),
                },
                UltraPhase {
                    id: "verify".to_string(),
                    prompt: format!("Verify and repair the project for: {goal}"),
                },
            ],
        }
    }
}

pub fn render_ultra_plan(plan: &UltraPlan) -> String {
    let mut out = format!(
        "goal: {}\nprofile: {}\nstyle: {}\nintent: {}\nphases:\n",
        quote_yaml_string(&plan.goal),
        quote_yaml_string(&plan.profile),
        quote_yaml_string(&plan.style),
        quote_yaml_string(&plan.intent)
    );
    for phase in &plan.phases {
        out.push_str(&format!("  - id: {}\n", quote_yaml_string(&phase.id)));
        out.push_str(&format!(
            "    prompt: {}\n",
            quote_yaml_string(&phase.prompt)
        ));
    }
    out
}

pub(crate) fn quote_yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

pub fn parse_ultra_plan(text: &str) -> anyhow::Result<UltraPlan> {
    let text = extract_yaml(text);
    let mut goal = String::new();
    let mut profile = "generic".to_string();
    let mut style = "default".to_string();
    let mut intent = "create".to_string();
    let mut phases = Vec::new();
    let mut current: Option<UltraPhase> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "phases:" {
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("goal:") {
            goal = unquote(value.trim());
        } else if let Some(value) = trimmed.strip_prefix("profile:") {
            profile = unquote(value.trim());
        } else if let Some(value) = trimmed.strip_prefix("style:") {
            style = unquote(value.trim());
        } else if let Some(value) = trimmed.strip_prefix("intent:") {
            intent = unquote(value.trim());
        } else if let Some(value) = trimmed.strip_prefix("- id:") {
            if let Some(phase) = current.take() {
                phases.push(phase);
            }
            current = Some(UltraPhase {
                id: unquote(value.trim()),
                prompt: String::new(),
            });
        } else if let Some(value) = trimmed.strip_prefix("prompt:")
            && let Some(phase) = current.as_mut()
        {
            phase.prompt = unquote(value.trim());
        }
    }
    if let Some(phase) = current {
        phases.push(phase);
    }
    if goal.is_empty() {
        anyhow::bail!("UltraPlan missing goal");
    }
    if phases.is_empty() {
        anyhow::bail!("UltraPlan has no phases");
    }
    Ok(UltraPlan {
        goal,
        profile,
        style,
        intent,
        phases,
    })
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        serde_json::from_str(value).unwrap_or_else(|_| value.trim_matches('"').to_string())
    } else {
        value.trim_matches('"').trim_matches('\'').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ultra_yaml_round_trip() {
        let plan = UltraPlan::deterministic("goal", "nextjs", "default", "create");
        assert_eq!(parse_ultra_plan(&render_ultra_plan(&plan)).unwrap(), plan);
    }

    #[test]
    fn ultra_yaml_round_trip_preserves_escaped_and_multiline_prompts() {
        let plan = UltraPlan {
            goal: "厚いゲーム: quotes \"inside\", slash \\, and multiline\nsecond line"
                .to_string(),
            profile: "nextjs".to_string(),
            style: "default".to_string(),
            intent: "recover".to_string(),
            phases: vec![
                UltraPhase {
                    id: "inspect-current-state".to_string(),
                    prompt: "Inspect files with escaped quotes like \\\"boss\\\" and Windows path C:\\tmp\\game.\n日本語の行も保持する。".to_string(),
                },
                UltraPhase {
                    id: "repair-final-acceptance".to_string(),
                    prompt: "Repair the generated thick game without restarting.\nFailure evidence:\n- ./src/app/game.ts\n- Error:\n-   x Expected ',', got '}'\n- > Build failed because of webpack errors\nKeep template literals such as `Score: ${score}` intact.".to_string(),
                },
                UltraPhase {
                    id: "verify-recovery".to_string(),
                    prompt: "Run `npm run build`; if it fails, keep the exact SWC frame and repair only the syntax error.".to_string(),
                },
            ],
        };

        let rendered = render_ultra_plan(&plan);
        let parsed = parse_ultra_plan(&rendered).unwrap();
        assert_eq!(parsed, plan);
        assert_eq!(parse_ultra_plan(&render_ultra_plan(&parsed)).unwrap(), plan);
    }

    #[test]
    fn fenced_yaml_is_supported() {
        let plan = UltraPlan::deterministic("goal", "nextjs", "default", "create");
        let text = format!("```yaml\n{}\n```", render_ultra_plan(&plan));
        assert_eq!(parse_ultra_plan(&text).unwrap(), plan);
    }

    #[test]
    fn fenced_goal_and_prompt_round_trip() {
        let fenced = "Fix the failure:\r\n```python\r\nprint('hello')\r\n```\r\nand:\r\n```\r\nsecond\r\n```";
        let plan = UltraPlan {
            goal: fenced.to_string(),
            profile: "generic".to_string(),
            style: "default".to_string(),
            intent: "recover".to_string(),
            phases: vec![UltraPhase {
                id: "repair-failure".to_string(),
                prompt: format!("Repair:\r\n```\r\n{fenced}\r\n```"),
            }],
        };
        assert_eq!(parse_ultra_plan(&render_ultra_plan(&plan)).unwrap(), plan);
    }

    #[test]
    fn host_rendered_recovery_header_with_fenced_original_goal_round_trips() {
        let plan = UltraPlan::deterministic("goal", "generic", "default", "recover");
        let rendered = format!(
            "# Recovery diff summary\n# anvil-recovery-ultra-plan\nrecovery_schema_version: \"1\"\nrecovery_original_goal: {}\n{}",
            quote_yaml_string("Original:\r\n```\r\ncode\r\n```"),
            render_ultra_plan(&plan)
        );
        assert_eq!(parse_ultra_plan(&rendered).unwrap(), plan);
    }

    #[test]
    fn fenced_wrapper_with_block_scalar_fences_still_parses() {
        let text = "Here is the plan:\n```yaml\n# comment\ngoal: \"goal\"\nprofile: \"generic\"\nstyle: \"default\"\nintent: \"create\"\nnotes: |\n  ```\n  nested fence\n  ```\nphases:\n  - id: \"verify\"\n    prompt: \"run checks\"\n```\nDone.\n";
        let plan = UltraPlan {
            goal: "goal".to_string(),
            profile: "generic".to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: vec![UltraPhase {
                id: "verify".to_string(),
                prompt: "run checks".to_string(),
            }],
        };
        assert_eq!(parse_ultra_plan(text).unwrap(), plan);
    }

    #[test]
    fn fenced_wrapper_with_fenced_goal_round_trips() {
        let plan = UltraPlan {
            goal: "x:\r\n```yaml\r\n```".to_string(),
            ..UltraPlan::deterministic("goal", "generic", "default", "create")
        };
        let text = format!("```yaml\n{}\n```", render_ultra_plan(&plan));
        assert_eq!(parse_ultra_plan(&text).unwrap(), plan);
    }

    #[test]
    fn unclosed_fence_and_empty_replies_keep_the_missing_goal_contract() {
        let plan = UltraPlan::deterministic("goal", "generic", "default", "create");
        let unclosed = format!("```yaml\n{}", render_ultra_plan(&plan));
        assert_eq!(parse_ultra_plan(&unclosed).unwrap(), plan);
        assert!(parse_ultra_plan("").is_err());
        assert!(parse_ultra_plan("   \n").is_err());
    }

    #[test]
    fn fence_atom_goals_round_trip_deterministically() {
        let atoms = [
            "```",
            "```yaml",
            ":",
            "\"",
            "'",
            "#",
            "\r\n",
            "\n",
            "日本語",
            "goal:",
        ];
        let mut cases = 0;
        for first in atoms {
            for second in atoms {
                for third in atoms {
                    let goal = format!("{first}{second}{third}");
                    let plan = UltraPlan {
                        goal: goal.clone(),
                        profile: "generic".to_string(),
                        style: "default".to_string(),
                        intent: "recover".to_string(),
                        phases: vec![UltraPhase {
                            id: "repair".to_string(),
                            prompt: format!("Repair {goal}"),
                        }],
                    };
                    assert_eq!(
                        parse_ultra_plan(&render_ultra_plan(&plan)).unwrap(),
                        plan,
                        "goal {goal:?}"
                    );
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, atoms.len() * atoms.len() * atoms.len());
    }
}
