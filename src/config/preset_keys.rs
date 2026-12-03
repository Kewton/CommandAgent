//! The preset keys a `[preset.<name>]` section may declare.
//!
//! Kept in a leaf so `src/config.rs` stays under its growth budget; the list
//! is re-exported from `crate::config` under the same name.

pub const SUPPORTED_PRESET_KEYS: &[&str] = &[
    "extends",
    "pack",
    "model",
    "provider",
    "base_url",
    "api_key_env",
    "api",
    "tool_protocol",
    "planner_model",
    "planner_provider",
    "planner_think",
    "classifier_model",
    "classifier_provider",
    "context_budget",
    "chat_timeout_secs",
    "num_predict",
    "profile",
    "narration",
    "footer",
    "stream",
    "stream_idle_timeout_secs",
    "stream_total_timeout_secs",
    "prompt_layout",
    "plan_preset",
    "openrouter_provider",
    "classifier_disable_thinking",
    "compatible_reasoning_replay",
];
