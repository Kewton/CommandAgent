use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use regex::Regex;

mod conditional_response;
mod route_selection;
use conditional_response::ResponseCheck;
pub(super) use route_selection::select_route;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ClientMutation {
    method: String,
    route: String,
    source: String,
    response_checked: bool,
}

pub(super) fn failure(root: &Path) -> Option<String> {
    if let Some(reason) = super::response_shape::failure(root) {
        return Some(reason);
    }
    let mutations = client_mutations(root);
    if mutations.is_empty() {
        return None;
    }
    let routes = api_routes(root);
    for mutation in mutations {
        let Some((path, content)) = select_route(&routes, &mutation.route) else {
            return Some(format!(
                "api_contract_failure: {} {} used by {} has no matching App Router route",
                mutation.method, mutation.route, mutation.source
            ));
        };
        if !exports_method(content, &mutation.method) {
            return Some(format!(
                "api_contract_failure: {} {} used by {} is not exported by {}",
                mutation.method,
                mutation.route,
                mutation.source,
                path.display()
            ));
        }
        if !mutation.response_checked {
            return Some(format!(
                "api_contract_failure: {} {} used by {} does not check Response.ok before accepting the mutation; accepted forms: `const res = await fetch(...)` then return/throw when `!res.ok`, a simple ternary whose two branches are both `await fetch(...)` bound to the same const and checked by the same guard, or `fetch(...).then((res) => ...)` whose callback returns/throws first when `!res.ok`, is only `if (res.ok) {{ ... }}`, or is `res.ok ? res.json() : null` with the next `.then((data) => ...)` returning/throwing first when `!data`",
                mutation.method, mutation.route, mutation.source
            ));
        }
    }
    None
}

fn client_mutations(root: &Path) -> BTreeSet<ClientMutation> {
    let pattern = Regex::new(
        r#"(?is)fetch\s*\(\s*["'`]([^"'`]+)["'`]\s*,\s*\{[^)]{0,1200}?\bmethod\s*:\s*["'`](POST|PUT|PATCH|DELETE)["'`]"#,
    )
    .expect("valid Next.js fetch mutation regex");
    let mut out = BTreeSet::new();
    for path in source_files(root) {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for captures in pattern.captures_iter(&content) {
            let Some(route) = captures
                .get(1)
                .map(|value| normalize_client_route(value.as_str()))
            else {
                continue;
            };
            if !route.starts_with("/api/") {
                continue;
            }
            let method = captures
                .get(2)
                .map(|value| value.as_str().to_ascii_uppercase())
                .unwrap_or_default();
            out.insert(ClientMutation {
                method,
                route,
                source: path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/"),
                response_checked: mutation_response_checked(&content, captures.get(0)),
            });
        }
    }
    out
}

fn mutation_response_checked(content: &str, matched: Option<regex::Match<'_>>) -> bool {
    let Some(matched) = matched else {
        return false;
    };
    let prefix_start = content[..matched.start()]
        .rfind([';', '\n', '{'])
        .map_or(0, |index| index + 1);
    let prefix = content[prefix_start..matched.start()].trim();
    let suffix_end = crate::util::floor_char_boundary(content, matched.end().saturating_add(4_096));
    let suffix = &content[matched.end()..suffix_end];
    match conditional_response::check(content, matched.start(), matched.end(), suffix_end) {
        ResponseCheck::Confirmed => return true,
        ResponseCheck::Unconfirmed => return false,
        ResponseCheck::NotApplicable => {}
    }
    match conditional_response::response_flow::check(
        content,
        matched.start(),
        matched.end(),
        suffix_end,
    ) {
        ResponseCheck::Confirmed => return true,
        ResponseCheck::Unconfirmed => return false,
        ResponseCheck::NotApplicable => {}
    }
    if prefix.starts_with("return ") || suffix.contains(").ok") || suffix.contains(").ok;") {
        return true;
    }
    let assignment =
        Regex::new(r"(?s)(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:await\s*)?$")
            .expect("valid fetch response assignment regex");
    let Some(name) = assignment
        .captures(prefix)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str())
    else {
        return false;
    };
    Regex::new(&format!(r"\b{}\s*\.\s*ok\b", regex::escape(name)))
        .expect("valid response ok regex")
        .is_match(suffix)
}

pub(super) fn api_routes(root: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    for path in source_files(root) {
        if api_route_segments(root, &path).is_none() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        out.push((relative, content));
    }
    out.sort_by(|left, right| left.0.cmp(&right.0));
    out
}

pub(super) fn route_matches(route_path: &Path, client_route: &str) -> bool {
    let Some(route_segments) = api_route_segments(Path::new(""), route_path) else {
        return false;
    };
    let client_segments = client_route
        .trim_matches('/')
        .split('/')
        .skip_while(|segment| *segment != "api")
        .skip(1)
        .collect::<Vec<_>>();
    route_segments.len() == client_segments.len()
        && route_segments
            .iter()
            .zip(client_segments)
            .all(|(registered, observed)| {
                (registered.starts_with('[') && registered.ends_with(']')) || registered == observed
            })
}

fn api_route_segments(root: &Path, path: &Path) -> Option<Vec<String>> {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let parts = relative
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect::<Vec<_>>();
    let app_index = parts.iter().position(|part| *part == "app")?;
    if parts.get(app_index + 1) != Some(&"api") {
        return None;
    }
    let file = parts.last()?.to_ascii_lowercase();
    if !matches!(
        file.as_str(),
        "route.ts" | "route.tsx" | "route.js" | "route.jsx"
    ) {
        return None;
    }
    Some(
        parts[app_index + 2..parts.len() - 1]
            .iter()
            .map(|part| (*part).to_string())
            .collect(),
    )
}

fn exports_method(content: &str, method: &str) -> bool {
    let pattern = Regex::new(&format!(
        r"(?m)\bexport\s+(?:(?:async\s+)?function|const)\s+{}\b",
        regex::escape(method)
    ))
    .expect("valid route method export regex");
    pattern.is_match(content)
}

fn normalize_client_route(route: &str) -> String {
    route
        .split(['?', '#'])
        .next()
        .unwrap_or(route)
        .trim_end_matches('/')
        .to_string()
}

pub(super) fn source_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if matches!(
                name.as_ref(),
                ".git" | ".next" | ".commandagent" | ".anvil" | "node_modules"
            ) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file()
                && path
                    .extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| {
                        matches!(
                            value.to_ascii_lowercase().as_str(),
                            "ts" | "tsx" | "js" | "jsx"
                        )
                    })
            {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response_checked(prefix: &str, suffix: &str) -> bool {
        let fetch = r#"fetch("/api/shifts", { method: "POST""#;
        let content = format!("// シフト ─ 😀\n{prefix}{fetch}{suffix}");
        let pattern = Regex::new(&regex::escape(fetch)).unwrap();
        mutation_response_checked(&content, pattern.find(&content))
    }

    #[test]
    fn response_window_handles_characters_around_every_utf8_cutoff() {
        for symbol in ["日", "─", "😀", "a"] {
            // Include both adjacent boundaries and every interior UTF-8 byte.
            for symbol_start in (4_096 - symbol.len() - 1)..=4_097 {
                for checked in [false, true] {
                    let head = if checked {
                        " });\nif (!response.ok) throw new Error();\n//"
                    } else {
                        " });\n//"
                    };
                    let suffix = format!(
                        "{head}{}{symbol}\n// end",
                        " ".repeat(symbol_start - head.len())
                    );
                    assert_eq!(
                        response_checked("const response = await ", &suffix),
                        checked,
                        "symbol={symbol:?}, symbol_start={symbol_start}, checked={checked}"
                    );
                }
            }
        }
    }

    #[test]
    fn response_check_must_fit_within_4096_bytes() {
        for symbol in ["日", "─", "😀", "a"] {
            for token in ["response.ok", ").ok"] {
                for token_end in [4_095, 4_096, 4_097] {
                    let head = " });\n/*";
                    let comment_end = "*/\n";
                    let padding = token_end - head.len() - comment_end.len() - token.len();
                    let suffix = format!(
                        "{head}{}{}{comment_end}{token};\n",
                        symbol.repeat(padding / symbol.len()),
                        " ".repeat(padding % symbol.len())
                    );
                    assert_eq!(
                        response_checked("const response = await ", &suffix),
                        token_end <= 4_096,
                        "symbol={symbol:?}, token={token:?}, token_end={token_end}"
                    );
                }
            }
        }
    }

    #[test]
    fn short_response_window_preserves_response_recognition() {
        for (prefix, suffix, expected) in [
            ("const response = await ", "", false),
            ("const response = await ", " }); // 保存 ─ 😀", false),
            ("const response = await ", " }); response.ok;", true),
            ("const response = await ", " }); other.ok;", false),
            ("const response = await ", " }); response.okay;", false),
            ("const response = await ", " }); myresponse.ok;", false),
            ("const response = await ", " }); response.status;", false),
            ("let result = await ", " }); result . ok;", true),
            ("var result = await ", " }); result.ok;", true),
            ("await ", " }); response.ok;", false),
            ("return await ", " });", true),
            ("const ok = (await ", " })).ok;", true),
        ] {
            assert_eq!(
                response_checked(prefix, suffix),
                expected,
                "{prefix}{suffix}"
            );
        }
        assert!(!mutation_response_checked("", None));
    }

    fn write(root: &Path, path: &str, content: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn rejects_client_method_missing_from_route_exports() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"fetch("/api/todos", { method: "DELETE" });"#,
        );
        write(
            root.path(),
            "src/app/api/todos/route.ts",
            "export async function GET() {}\nexport async function POST() {}\n",
        );

        let reason = failure(root.path()).expect("missing DELETE must fail");

        assert!(reason.contains("DELETE /api/todos"), "{reason}");
        assert!(reason.contains("src/app/api/todos/route.ts"), "{reason}");
    }

    #[test]
    fn accepts_exported_methods_and_dynamic_routes() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"
const patchResponse = await fetch(`/api/tasks/${id}`, { method: "PATCH" });
if (!patchResponse.ok) throw new Error("patch failed");
const postResponse = await fetch("/api/tasks", { method: "POST" });
if (!postResponse.ok) throw new Error("post failed");
const deleteResponse = await fetch(`/api/tasks/${id}`, { method: "DELETE" });
if (!deleteResponse.ok) throw new Error("delete failed");
const clearResponse = await fetch("/api/tasks", { method: "DELETE" });
if (!clearResponse.ok) throw new Error("clear failed");
"#,
        );
        write(
            root.path(),
            "src/app/api/tasks/route.ts",
            "export async function POST() {}\nexport async function DELETE() {}\n",
        );
        write(
            root.path(),
            "src/app/api/tasks/[id]/route.ts",
            "export const PATCH = async () => {};\nexport async function DELETE() {}\n",
        );

        assert_eq!(failure(root.path()), None);
    }

    #[test]
    fn rejects_ignored_mutation_response() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"await fetch("/api/tasks", { method: "DELETE" });"#,
        );
        write(
            root.path(),
            "src/app/api/tasks/route.ts",
            "export async function DELETE() {}\n",
        );

        let reason = failure(root.path()).expect("unchecked response must fail");

        assert!(reason.contains("does not check Response.ok"), "{reason}");
    }

    #[test]
    fn does_not_borrow_method_from_a_later_fetch_call() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"
fetch("/api/read-only", { cache: "no-store" });
const response = await fetch("/api/tasks", { method: "POST" });
if (!response.ok) throw new Error("post failed");
"#,
        );
        write(
            root.path(),
            "src/app/api/tasks/route.ts",
            "export async function POST() {}\n",
        );

        assert_eq!(failure(root.path()), None);
    }

    #[test]
    fn static_route_exporting_method_passes_next_to_dynamic_route_without_it() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"
const resetResponse = await fetch("/api/todos/reset", { method: "POST" });
if (!resetResponse.ok) throw new Error("reset failed");
"#,
        );
        write(
            root.path(),
            "src/app/api/todos/[id]/route.ts",
            "export async function PATCH() {}\nexport async function DELETE() {}\n",
        );
        write(
            root.path(),
            "src/app/api/todos/reset/route.ts",
            "export async function POST() {}\n",
        );

        assert_eq!(failure(root.path()), None);
    }

    #[test]
    fn removing_static_route_restores_the_dynamic_route_failure() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"
const resetResponse = await fetch("/api/todos/reset", { method: "POST" });
if (!resetResponse.ok) throw new Error("reset failed");
"#,
        );
        write(
            root.path(),
            "src/app/api/todos/[id]/route.ts",
            "export async function PATCH() {}\nexport async function DELETE() {}\n",
        );

        let reason = failure(root.path()).expect("missing POST must fail");

        assert!(reason.contains("POST /api/todos/reset"), "{reason}");
        assert!(
            reason.contains("is not exported by src/app/api/todos/[id]/route.ts"),
            "{reason}"
        );
    }

    #[test]
    fn static_route_without_method_fails_and_names_the_static_file() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"
const resetResponse = await fetch("/api/todos/reset", { method: "POST" });
if (!resetResponse.ok) throw new Error("reset failed");
"#,
        );
        write(
            root.path(),
            "src/app/api/todos/[id]/route.ts",
            "export async function POST() {}\nexport async function DELETE() {}\n",
        );
        write(
            root.path(),
            "src/app/api/todos/reset/route.ts",
            "export async function GET() {}\n",
        );

        let reason = failure(root.path()).expect("missing POST must fail");

        assert!(
            reason.contains("is not exported by src/app/api/todos/reset/route.ts"),
            "{reason}"
        );
        assert!(!reason.contains("[id]"), "{reason}");
    }

    #[test]
    fn missing_route_failure_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"
const resetResponse = await fetch("/api/todos/reset", { method: "POST" });
if (!resetResponse.ok) throw new Error("reset failed");
"#,
        );
        write(
            root.path(),
            "src/app/api/other/route.ts",
            "export async function POST() {}\n",
        );

        let reason = failure(root.path()).expect("missing route must fail");

        assert!(
            reason.contains(
                "POST /api/todos/reset used by src/app/page.tsx has no matching App Router route"
            ),
            "{reason}"
        );
    }

    #[test]
    fn unchecked_mutation_still_fails_on_the_static_route() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "src/app/page.tsx",
            r#"await fetch("/api/todos/reset", { method: "POST" });"#,
        );
        write(
            root.path(),
            "src/app/api/todos/[id]/route.ts",
            "export async function POST() {}\n",
        );
        write(
            root.path(),
            "src/app/api/todos/reset/route.ts",
            "export async function POST() {}\n",
        );

        let reason = failure(root.path()).expect("unchecked response must fail");

        assert!(reason.contains("does not check Response.ok"), "{reason}");
        assert!(reason.contains("used by src/app/page.tsx"), "{reason}");
    }
}
