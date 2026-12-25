//! Issue #1588: the release-quality and next-action lowering rule table.

#[allow(
    dead_code,
    reason = "the shared rule source also defines helpers this table does not exercise"
)]
#[path = "../src/planner/adjudication/terminal/release.rs"]
mod release;

fn apply(ok: bool, assurance: &str, release_quality: &str, next_action: &str) -> (String, String) {
    let mut release_quality = release_quality.to_string();
    let mut next_action = next_action.to_string();
    release::lower_release_completion(ok, assurance, &mut release_quality, &mut next_action);
    (release_quality, next_action)
}

#[test]
fn release_quality_and_next_action_rule_table_lowers_only() {
    for assurance in ["full", "partial", "reduced", "static", "other", ""] {
        for ok in [true, false] {
            let expected_release = match (ok, assurance) {
                (false, _) => "failed",
                (true, "full") => "release_ready",
                (true, "partial") => "partial",
                (true, _) => "not_checked",
            };
            let expected_next = if !ok {
                "fix_command_failure"
            } else if assurance == "full" {
                "none"
            } else {
                "run_acceptance_or_review_changes"
            };

            let (release_quality, next_action) = apply(ok, assurance, "release_ready", "none");
            assert_eq!(
                release_quality, expected_release,
                "ok={ok} assurance={assurance:?}"
            );
            assert_eq!(
                next_action, expected_next,
                "ok={ok} assurance={assurance:?}"
            );

            let mut repeated_quality = release_quality.clone();
            let mut repeated_next = next_action.clone();
            release::lower_release_completion(
                ok,
                assurance,
                &mut repeated_quality,
                &mut repeated_next,
            );
            assert_eq!(
                (repeated_quality, repeated_next),
                (release_quality.clone(), next_action.clone()),
                "applying twice must give the same values: ok={ok} assurance={assurance:?}"
            );

            for kept in ["not_checked", "partial", "failed"] {
                let (release_quality, _) = apply(ok, assurance, kept, "none");
                assert_eq!(
                    release_quality, kept,
                    "a non-release_ready value is kept: ok={ok} assurance={assurance:?}"
                );
            }

            let specific = "repair_final_acceptance_failure";
            let (release_quality, next_action) = apply(ok, assurance, "release_ready", specific);
            assert_eq!(release_quality, expected_release);
            assert_eq!(
                next_action, specific,
                "a more specific next action is kept: ok={ok} assurance={assurance:?}"
            );
        }
    }
}

#[test]
fn next_action_run_acceptance_lowers_only_for_success_not_full_or_process_failure() {
    for assurance in ["full", "partial", "reduced", "static", "other", ""] {
        let (_, next_action) = apply(
            true,
            assurance,
            "not_checked",
            "run_acceptance_or_review_changes",
        );
        assert_eq!(
            next_action, "run_acceptance_or_review_changes",
            "success keeps run_acceptance for assurance={assurance:?}"
        );

        let (_, next_action) = apply(
            false,
            assurance,
            "not_checked",
            "run_acceptance_or_review_changes",
        );
        assert_eq!(
            next_action, "fix_command_failure",
            "process failure lowers run_acceptance for assurance={assurance:?}"
        );
    }
}
