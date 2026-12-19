//! Actionable guidance for the built-in default model when it is missing.
//!
//! `DEFAULT_MODEL` is a specific local quantization tag. A third-party user who
//! omits both `--model` and a preset `model` therefore starts with a model the
//! Ollama host may not have. The generic `ollama pull <model>` hint is not
//! useful then: it asks for the tag the user never chose. This leaf renders the
//! first-run guidance instead. It never picks a model or pulls one.

use std::io::Read;
use std::sync::mpsc;
use std::time::Duration;

use crate::config::{DEFAULT_MODEL, Provider};

const MAX_DISPLAYED_MODELS: usize = 10;
const MAX_MODEL_ID_CHARS: usize = 120;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Whether `model` is the built-in default model ID.
pub(crate) fn is_builtin_default(model: &str) -> bool {
    model == DEFAULT_MODEL
}

/// Whether the built-in default model was used because no `--model` or preset
/// `model` supplied it. The source strings are the ones `config::resolution`
/// records, for example `default` and `default:planner`.
pub(crate) fn uses_builtin_default(source: &str, model: &str) -> bool {
    matches!(source, "default" | "default:planner") && is_builtin_default(model)
}

/// Whether the planner used the built-in default. A planner that matched the
/// executor provider inherits the executor model with the source `default`
/// even when that model was supplied by a flag or a preset, so the executor's
/// source decides for an inherited planner.
pub(crate) fn planner_uses_builtin_default(
    planner_source: &str,
    planner_model: &str,
    planner_provider: Provider,
    executor_source: &str,
    executor_model: &str,
    executor_provider: Provider,
) -> bool {
    if planner_source == "default" {
        // `config::resolution` records `default` for a planner model only when
        // it inherited the executor model, so the executor's source decides.
        return planner_provider == executor_provider
            && planner_model == executor_model
            && uses_builtin_default(executor_source, executor_model);
    }
    uses_builtin_default(planner_source, planner_model)
}

/// Whether the classifier used the built-in default. A classifier running with
/// overrides is the classifier role even when its call scope is a planner step,
/// so the classifier's own source decides. `config::resolution` records
/// `default:planner` for a classifier that inherited the planner model, so an
/// inherited classifier traces the planner, and a planner that inherited the
/// executor traces the executor. An explicit classifier model keeps its own
/// guidance even when its ID equals the built-in default.
#[allow(
    clippy::too_many_arguments,
    reason = "one role per argument keeps the inherit chain readable"
)]
pub(crate) fn classifier_uses_builtin_default(
    classifier_source: &str,
    classifier_model: &str,
    classifier_provider: Provider,
    planner_source: &str,
    planner_model: &str,
    planner_provider: Provider,
    executor_source: &str,
    executor_model: &str,
    executor_provider: Provider,
) -> bool {
    if classifier_source == "default:planner" {
        return classifier_provider == planner_provider
            && classifier_model == planner_model
            && planner_uses_builtin_default(
                planner_source,
                planner_model,
                planner_provider,
                executor_source,
                executor_model,
                executor_provider,
            );
    }
    uses_builtin_default(classifier_source, classifier_model)
}

/// Fixed, actionable guidance shown when the built-in default model is absent
/// from the Ollama host. It names the model, says the built-in default was
/// used, and gives the ways forward without pulling anything.
pub(crate) fn missing_default_model_guidance(model: &str) -> String {
    missing_default_model_guidance_with_models(model, None)
}

pub(crate) fn missing_default_model_guidance_with_models(
    model: &str,
    models: Option<&[String]>,
) -> String {
    let detected = models.map(displayed_models).unwrap_or_default();
    if detected.is_empty() {
        format!(
            "The built-in default model `{model}` was used because neither `--model` nor a preset `model` was set, but it is not installed on this Ollama server. Run `commandagent --init` to choose a model, or `ollama list` to see local models, then pass one with `commandagent --provider ollama --model \"<id>\"` or set `model` in a `.commandagent/config.toml` preset."
        )
    } else {
        format!(
            "The built-in default model `{model}` was used because neither `--model` nor a preset `model` was set, but it is not installed on this Ollama server. Detected local models: {detected}. Start with `commandagent --init` to choose a model, or `ollama list` to see all local models, then pass one with `commandagent --provider ollama --model \"<id>\"` or set `model` in a `.commandagent/config.toml` preset."
        )
    }
}

fn displayed_models(models: &[String]) -> String {
    let safe: Vec<String> = models
        .iter()
        .filter_map(|id| display_model_id(id))
        .collect();
    let shown = safe.len().min(MAX_DISPLAYED_MODELS);
    let mut text = safe[..shown]
        .iter()
        .map(|id| format!("`{id}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if safe.len() > shown {
        text.push_str(&format!(" (and {} more)", safe.len() - shown));
    }
    text
}

fn display_model_id(id: &str) -> Option<String> {
    let sanitized = crate::onboarding::detect::display_safe(id);
    let trimmed = sanitized.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|character| *character != '`')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.chars().count() > MAX_MODEL_ID_CHARS {
        let mut truncated: String = cleaned.chars().take(MAX_MODEL_ID_CHARS).collect();
        truncated.push_str("...");
        Some(truncated)
    } else {
        Some(cleaned)
    }
}

pub(crate) fn allowed_probe_base(host: &str, offline: bool) -> Option<String> {
    let normalized = crate::onboarding::detect::validate_base_url(host)?;
    let base = reqwest::Url::parse(&normalized).ok()?;
    if offline && !crate::onboarding::detect::is_loopback(&base) {
        return None;
    }
    Some(normalized)
}

pub(crate) fn detect_ollama_models(host: &str, offline: bool) -> Option<Vec<String>> {
    if crate::structured_budget::entry::selected()
        || crate::structured_budget::entry::refuse_a_control_the_start_takes().is_err()
    {
        return None;
    }
    let normalized = allowed_probe_base(host, offline)?;
    let url = format!("{normalized}/api/tags");
    let deadline = crate::onboarding::detect::PROBE_DEADLINE;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(fetch_tags(&url, deadline));
    });
    let models = receiver.recv_timeout(deadline).ok()??;
    (!models.is_empty()).then_some(models)
}

fn fetch_tags(url: &str, deadline: Duration) -> Option<Vec<String>> {
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(0)
        .timeout(deadline)
        .connect_timeout(deadline)
        .build()
        .ok()?;
    let response = client.get(url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let body = String::from_utf8(body).ok()?;
    crate::providers::ollama::parse_tags_response(&body).ok()
}

pub(crate) fn is_ollama_model_not_found(error: &anyhow::Error, model: &str) -> bool {
    let message = error.to_string();
    message.starts_with("Ollama request failed: HTTP 404")
        && message.contains(&format!("Model `{model}` was not found"))
}

/// Replaces the generic Ollama model-not-found hint with the built-in-default
/// guidance, and returns any other error unchanged. The caller decides from the
/// configuration source whether the default was used, so an explicit model
/// keeps the `ollama pull` hint even when its ID is the built-in default.
pub(crate) fn rewrite_ollama_model_not_found(error: anyhow::Error, model: &str) -> anyhow::Error {
    rewrite_ollama_model_not_found_with_models(error, model, None)
}

pub(crate) fn rewrite_ollama_model_not_found_with_models(
    error: anyhow::Error,
    model: &str,
    models: Option<&[String]>,
) -> anyhow::Error {
    if !is_ollama_model_not_found(&error, model) {
        return error;
    }
    let message = error.to_string();
    let head = message
        .lines()
        .next()
        .unwrap_or("Ollama request failed: HTTP 404");
    anyhow::anyhow!(
        "{head}\nHint: {} Then run `commandagent --doctor`.",
        missing_default_model_guidance_with_models(model, models)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_default_is_recognized_and_other_models_are_not() {
        assert!(is_builtin_default(DEFAULT_MODEL));
        assert!(!is_builtin_default("qwen3:latest"));
        assert!(!is_builtin_default(""));
    }

    #[test]
    fn built_in_default_requires_a_default_source() {
        assert!(uses_builtin_default("default", DEFAULT_MODEL));
        assert!(uses_builtin_default("default:planner", DEFAULT_MODEL));
        assert!(!uses_builtin_default("flag", DEFAULT_MODEL));
        assert!(!uses_builtin_default("preset:local", DEFAULT_MODEL));
        assert!(!uses_builtin_default("default", "qwen3:latest"));
    }

    #[test]
    fn guidance_names_the_model_and_every_way_forward() {
        let guidance = missing_default_model_guidance(DEFAULT_MODEL);

        assert!(guidance.contains(DEFAULT_MODEL), "{guidance}");
        assert!(guidance.contains("built-in default"), "{guidance}");
        assert!(guidance.contains("ollama list"), "{guidance}");
        assert!(
            guidance.contains("commandagent --provider ollama --model"),
            "{guidance}"
        );
        assert!(guidance.contains(".commandagent/config.toml"), "{guidance}");
        assert!(guidance.contains("preset"), "{guidance}");
        assert!(!guidance.contains("ollama pull"), "{guidance}");
    }

    #[test]
    fn inherited_planner_uses_the_executor_source() {
        assert!(planner_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!planner_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!planner_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn explicit_planner_source_wins_over_inheritance() {
        assert!(!planner_uses_builtin_default(
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!planner_uses_builtin_default(
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn classifier_own_source_decides_even_for_a_planner_step() {
        assert!(classifier_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "flag",
            "planner",
            Provider::Ollama,
            "flag",
            "executor",
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn inherited_classifier_traces_the_planner_then_the_executor() {
        assert!(classifier_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL,
            Provider::Ollama,
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn ollama_not_found_hint_is_rewritten_for_the_built_in_default() {
        let original = anyhow::anyhow!(
            "Ollama request failed: HTTP 404 Not Found\nHint: Model `{DEFAULT_MODEL}` was not found. Run `ollama pull {DEFAULT_MODEL}`, then run `commandagent --doctor`."
        );

        let rewritten = rewrite_ollama_model_not_found(original, DEFAULT_MODEL).to_string();

        assert!(
            rewritten.starts_with("Ollama request failed: HTTP 404 Not Found\nHint: "),
            "{rewritten}"
        );
        assert!(rewritten.contains("built-in default"), "{rewritten}");
        assert!(rewritten.contains("ollama list"), "{rewritten}");
        assert!(!rewritten.contains("ollama pull"), "{rewritten}");
    }

    #[test]
    fn other_errors_are_not_rewritten() {
        let original = anyhow::anyhow!("Ollama request failed: HTTP 404 Not Found");
        let kept = rewrite_ollama_model_not_found(original, "other:latest").to_string();
        assert_eq!(kept, "Ollama request failed: HTTP 404 Not Found");
    }

    #[test]
    fn guidance_without_models_points_to_init_and_keeps_other_paths() {
        let guidance = missing_default_model_guidance(DEFAULT_MODEL);
        assert!(guidance.contains("commandagent --init"), "{guidance}");
        assert!(guidance.contains("ollama list"), "{guidance}");
        assert!(
            guidance.contains("commandagent --provider ollama --model"),
            "{guidance}"
        );
        assert!(guidance.contains(".commandagent/config.toml"), "{guidance}");
        assert!(!guidance.contains("ollama pull"), "{guidance}");
    }

    #[test]
    fn guidance_with_models_lists_them_and_recommends_init_first() {
        let models = vec!["qwen3:latest".to_string(), "llama3:8b".to_string()];
        let guidance = missing_default_model_guidance_with_models(DEFAULT_MODEL, Some(&models));

        assert!(guidance.contains("`qwen3:latest`"), "{guidance}");
        assert!(guidance.contains("`llama3:8b`"), "{guidance}");
        assert!(guidance.contains("commandagent --init"), "{guidance}");
        assert!(guidance.contains("ollama list"), "{guidance}");
        assert!(guidance.contains("built-in default"), "{guidance}");
        assert!(!guidance.contains("ollama pull"), "{guidance}");
        let init_at = guidance.find("commandagent --init").expect("init hint");
        let list_at = guidance.find("ollama list").expect("list hint");
        assert!(init_at < list_at, "{guidance}");
    }

    #[test]
    fn guidance_bounds_the_detected_model_list_and_sanitizes_ids() {
        let models: Vec<String> = (0..12)
            .map(|index| format!("model-\u{1b}[31m{index}"))
            .collect();
        let guidance = missing_default_model_guidance_with_models(DEFAULT_MODEL, Some(&models));

        assert!(guidance.contains("`model-[31m0`"), "{guidance}");
        assert!(guidance.contains("`model-[31m9`"), "{guidance}");
        assert!(!guidance.contains("model-[31m10"), "{guidance}");
        assert!(guidance.contains("(and 2 more)"), "{guidance}");
        assert!(!guidance.contains('\u{1b}'), "{guidance}");
    }

    #[test]
    fn guidance_truncates_long_model_ids_and_drops_noisy_ids() {
        let long = "a".repeat(500);
        let models = vec![
            long.clone(),
            "   ".to_string(),
            "qwen`3".to_string(),
            "\u{1b}".to_string(),
        ];
        let guidance = missing_default_model_guidance_with_models(DEFAULT_MODEL, Some(&models));
        let listed = guidance
            .split("Detected local models: ")
            .nth(1)
            .expect("detected list");

        assert!(!guidance.contains(&long), "long id leaked: {guidance}");
        assert!(guidance.contains("..."), "{guidance}");
        assert!(listed.len() < 400, "{listed}");
        assert!(guidance.contains("`qwen3`"), "{guidance}");
        assert!(!guidance.contains("qwen`3"), "{guidance}");
        assert!(!guidance.contains("`   `"), "{guidance}");
    }

    #[test]
    fn empty_or_unsafe_model_lists_fall_back_to_the_plain_guidance() {
        let empty = missing_default_model_guidance_with_models(DEFAULT_MODEL, Some(&[]));
        let unsafe_ids = vec!["\u{1b}".to_string(), "\u{202e}".to_string()];
        let unsafe_text =
            missing_default_model_guidance_with_models(DEFAULT_MODEL, Some(&unsafe_ids));

        assert_eq!(empty, missing_default_model_guidance(DEFAULT_MODEL));
        assert_eq!(unsafe_text, missing_default_model_guidance(DEFAULT_MODEL));
    }

    #[test]
    fn rewrite_with_models_includes_the_detected_list() {
        let original = anyhow::anyhow!(
            "Ollama request failed: HTTP 404 Not Found\nHint: Model `{DEFAULT_MODEL}` was not found. Run `ollama pull {DEFAULT_MODEL}`, then run `commandagent --doctor`."
        );
        let models = vec!["qwen3:latest".to_string()];

        let rewritten =
            rewrite_ollama_model_not_found_with_models(original, DEFAULT_MODEL, Some(&models))
                .to_string();

        assert!(rewritten.contains("`qwen3:latest`"), "{rewritten}");
        assert!(rewritten.contains("commandagent --init"), "{rewritten}");
        assert!(!rewritten.contains("ollama pull"), "{rewritten}");
    }

    #[test]
    fn detect_models_reads_tags_from_a_loopback_host() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let read = stream.read(&mut request).expect("request");
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            assert!(request.starts_with("GET /api/tags "), "{request}");
            let body = r#"{"models":[{"name":"qwen3:latest"},{"name":"llama3:8b"}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });

        let models = detect_ollama_models(&format!("http://{address}"), false);
        server.join().expect("server");

        assert_eq!(
            models,
            Some(vec!["qwen3:latest".to_string(), "llama3:8b".to_string()])
        );
    }

    #[test]
    fn detect_models_returns_none_when_the_probe_fails_or_is_empty() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).expect("request");
            write!(
                stream,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .expect("response");
        });
        assert_eq!(
            detect_ollama_models(&format!("http://{address}"), false),
            None
        );
        server.join().expect("server");

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).expect("request");
            let body = r#"{"models":[]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });
        assert_eq!(
            detect_ollama_models(&format!("http://{address}"), false),
            None
        );
        server.join().expect("server");
    }

    #[test]
    fn offline_probe_skips_non_loopback_hosts() {
        assert_eq!(allowed_probe_base("http://192.0.2.10:11434", true), None);
        assert!(
            allowed_probe_base("http://192.0.2.10:11434", false).is_some(),
            "online runs probe their configured Ollama host"
        );
        assert!(
            allowed_probe_base("http://127.0.0.1:11434", true).is_some(),
            "offline runs still probe a loopback Ollama host"
        );
        assert!(allowed_probe_base("http://localhost:11434", true).is_some());
    }

    #[test]
    fn offline_probe_reads_tags_from_a_loopback_host() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let server = std::thread::spawn(move || {
            while !server_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking");
                        let mut request = [0_u8; 1024];
                        let _ = stream.read(&mut request).expect("request");
                        let body = r#"{"models":[{"name":"qwen3:latest"}]}"#;
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .expect("response");
                        return;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(2)),
                }
            }
        });

        let models = detect_ollama_models(&format!("http://{address}"), true);
        stop.store(true, Ordering::SeqCst);
        server.join().expect("server");

        assert_eq!(models, Some(vec!["qwen3:latest".to_string()]));
    }

    #[test]
    fn detect_models_gives_up_at_the_probe_deadline() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).expect("request");
            std::thread::sleep(Duration::from_secs(3));
        });

        let started = std::time::Instant::now();
        let models = detect_ollama_models(&format!("http://{address}"), false);
        let elapsed = started.elapsed();
        drop(server);

        assert_eq!(models, None);
        assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    }

    #[test]
    fn detect_models_rejects_a_non_http_host_without_sending() {
        assert_eq!(detect_ollama_models("file:///etc/passwd", false), None);
    }
}
