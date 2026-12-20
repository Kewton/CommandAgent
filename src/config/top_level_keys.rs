//! The keys a top-level `config.toml` may declare.
//!
//! Kept in a leaf so `src/config.rs` stays under its growth budget; the list
//! is re-exported from `crate::config` under the same name.

pub const SUPPORTED_TOP_LEVEL_KEYS: &[&str] = &[
    "extension_root",
    "default_preset",
    "narration",
    "footer",
    "stream",
    "prompt_layout",
    "plan_preset",
    "lang",
    "request_pattern",
    "request_pattern_threshold",
    "request_pattern_endpoint",
    "request_pattern_model",
    "request_pattern_timeout_secs",
];
