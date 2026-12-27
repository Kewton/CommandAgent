use crate::planner::profile::DomainProfile;
use crate::planner::profiles::nextjs::NextjsProfile;
use crate::planner::required_checks::{RequiredChecks, intent_required_checks};

pub(crate) fn required_checks(intent: &str, request: &str) -> RequiredChecks {
    if intent != "create" {
        return intent_required_checks(intent);
    }
    let static_request = accepted_static_shape(request);
    let has_capability = !NextjsProfile
        .infer_required_capabilities(request)
        .is_empty();
    let mut checks = vec!["build", "browser_route"];
    if !static_request || has_capability {
        checks.push("interaction_state");
    }
    checks.push("T1_testimony");
    RequiredChecks::new(checks)
}

pub(crate) fn accepted_static_shape(request: &str) -> bool {
    accepted_english_static_shape(request) || accepted_japanese_static_shape(request)
}

fn accepted_english_static_shape(request: &str) -> bool {
    let text = request.trim();
    let text = text
        .strip_suffix('.')
        .or_else(|| text.strip_suffix('!'))
        .unwrap_or(text)
        .trim();
    let tokens = text.split_whitespace().collect::<Vec<_>>();
    let mut index = 0;
    let Some(verb) = tokens.get(index) else {
        return false;
    };
    if !matches!(
        verb.to_ascii_lowercase().as_str(),
        "create" | "build" | "make"
    ) {
        return false;
    }
    index += 1;
    if tokens.get(index).is_some_and(|token| {
        matches!(
            token.to_ascii_lowercase().as_str(),
            "a" | "an" | "the"
        )
    }) {
        index += 1;
    }
    if tokens.get(index).is_some_and(|token| {
        matches!(
            token.to_ascii_lowercase().as_str(),
            "next.js" | "nextjs"
        )
    }) {
        index += 1;
    }
    let Some(static_token) = tokens.get(index) else {
        return false;
    };
    if static_token.eq_ignore_ascii_case("static") {
        index += 1;
    } else {
        return false;
    }
    let Some(deliverable) = tokens.get(index) else {
        return false;
    };
    if !matches!(
        deliverable.to_ascii_lowercase().as_str(),
        "page" | "site" | "website"
    ) {
        return false;
    }
    index + 1 == tokens.len()
}

fn accepted_japanese_static_shape(request: &str) -> bool {
    let text = request.trim();
    let text = text
        .strip_suffix('。')
        .or_else(|| text.strip_suffix('!'))
        .unwrap_or(text)
        .trim();
    let rest = text
        .strip_prefix("Next.js で")
        .or_else(|| text.strip_prefix("Next.jsで"))
        .unwrap_or(text);
    let suffixes = [
        "静的なページを作って",
        "静的なページを作成して",
        "静的なページを作ってください",
        "静的なページを作成してください",
        "静的なサイトを作って",
        "静的なサイトを作成して",
        "静的なサイトを作ってください",
        "静的なサイトを作成してください",
    ];
    suffixes.iter().any(|suffix| rest == *suffix)
}
