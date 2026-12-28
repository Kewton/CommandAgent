use super::required_checks;

fn ids(request: &str) -> Vec<String> {
    required_checks::required_checks("create", request)
        .ids()
        .to_vec()
}

fn requires_interaction(request: &str) -> bool {
    required_checks::required_checks("create", request).interaction_state()
}

fn requires_browser(request: &str) -> bool {
    required_checks::required_checks("create", request).browser_route()
}

#[test]
fn wordless_requests_require_browser_and_interaction_in_english_and_japanese() {
    for request in [
        "Create a quiz app",
        "Create a calculator app",
        "Create a counter app",
        "Create a weather dashboard",
        "Create a todo app",
        "Create a form",
        "電卓アプリを作ってください",
        "天気ダッシュボードを作成してください",
        "カウンターを作ってください",
        "フォームを作成してください",
        "Create a Pomodoro timer",
        "Create a kanban board",
        "Create an expense tracker",
        "Create a survey app",
        "Create a reservation form",
        "Create an inventory table",
        "家計簿アプリを作ってください",
    ] {
        assert!(requires_browser(request), "{request}");
        assert!(requires_interaction(request), "{request}");
    }
}

#[test]
fn accepted_static_shapes_drop_only_interaction() {
    for request in [
        "Create a static page",
        "Build a Next.js static site",
        "Make the static website.",
        "Create a static page!",
        "静的なページを作って",
        "Next.js で静的なページを作成してください",
        "Next.jsで静的なサイトを作ってください。",
    ] {
        assert!(requires_browser(request), "{request}");
        assert!(!requires_interaction(request), "{request}");
        assert_eq!(
            ids(request),
            vec!["build", "browser_route", "T1_testimony"]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>(),
            "{request}"
        );
    }
}

#[test]
fn static_shapes_are_closed_and_any_tail_keeps_interaction() {
    for request in [
        "Create a quiz app, not a static page",
        "Create a static page instead of a static page",
        "Build a static site rather than a static site",
        "Create more than just a static page",
        "Turn this static page into a quiz",
        "Create a static page, then make it a quiz",
        "Make the static page a quiz",
        "Create a static about page",
        "Create a static page for pricing",
        "Create a static page about the team",
        "Create a static Next.js page",
        "静的なページではなく、クイズを作って",
        "静的なページをやめて、計算できるようにして",
        "静的なページを作って、次にクイズを作って",
        "Create a static page with a monthly yearly toggle",
        "静的なページにフォームを置いて",
        " Create a static page",
        "Create a static page ",
        "Create a static page .",
        "Create  a static page",
        "Create a static page..",
        "静的なページを作って 。",
        "静的なページを作って。。",
        "Create a static page at src/app/page.tsx",
        "静的なページを作ってください。追加でフォームも",
    ] {
        assert!(requires_interaction(request), "{request}");
    }
}

#[test]
fn package_names_entry_forms_and_script_variants_keep_the_default_checks() {
    for request in [
        "Create @acme/quiz-portal",
        "Build weather-widget",
        "Make counter-demo",
        "Create a calculator app at src/app/page.tsx",
        "Create a quiz app with app/page.js",
        "Create a counter app using pages/index.tsx",
        "Create a form app using npm run dev and npm run build",
        "Build a Next.js interactive app with a custom scripts.dev port",
    ] {
        assert!(requires_browser(request), "{request}");
        assert!(requires_interaction(request), "{request}");
    }
}

#[test]
fn static_negations_and_other_meanings_require_both() {
    for request in [
        "not static",
        "non-static",
        "静的ではない",
        "静的じゃない",
        "Create a static typing app",
        "Create a static analysis tool",
        "Create a static assets folder",
        "静的解析アプリを作って",
        "静的型付けツールを作って",
        "about page",
        "Create an about page",
    ] {
        assert!(requires_browser(request), "{request}");
        assert!(requires_interaction(request), "{request}");
    }
}

#[test]
fn inferred_capability_keeps_interaction_even_for_an_accepted_static_shape() {
    let request = "Create a static page with a form";
    assert!(requires_interaction(request));
    assert!(requires_browser(request));
}

#[test]
fn non_create_intents_use_the_intent_contract() {
    let fix = required_checks::required_checks("fix", "Create a static page");
    assert!(!fix.browser_route());
    assert!(!fix.interaction_state());
    assert!(!fix.ids().is_empty());
}
