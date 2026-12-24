//! Select the App Router route file Next.js serves for a client URL.
//!
//! Matching eligibility stays in `route_matches`; this module only ranks the
//! routes that already match. Precedence is compared segment by segment from
//! the URL root: static literal beats dynamic `[x]`, which beats catch-all
//! `[...x]`, which beats optional catch-all `[[...x]]`.

use std::path::{Path, PathBuf};

use super::{api_route_segments, route_matches};

pub(in super::super) fn select_route<'a>(
    routes: &'a [(PathBuf, String)],
    client_route: &str,
) -> Option<&'a (PathBuf, String)> {
    routes
        .iter()
        .filter(|(path, _)| route_matches(path, client_route))
        .min_by_key(|(path, _)| precedence(path))
}

fn precedence(path: &Path) -> Vec<u8> {
    match api_route_segments(Path::new(""), path) {
        Some(segments) => segments
            .iter()
            .map(|segment| segment_rank(segment))
            .collect(),
        None => vec![u8::MAX],
    }
}

fn segment_rank(segment: &str) -> u8 {
    if segment.starts_with("[[...") && segment.ends_with("]]") {
        3
    } else if segment.starts_with("[...") && segment.ends_with(']') {
        2
    } else if segment.starts_with('[') && segment.ends_with(']') {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes(paths: &[&str]) -> Vec<(PathBuf, String)> {
        paths
            .iter()
            .map(|path| (PathBuf::from(*path), String::new()))
            .collect()
    }

    fn selected<'a>(routes: &'a [(PathBuf, String)], client_route: &str) -> Option<&'a str> {
        select_route(routes, client_route).map(|(path, _)| path.to_str().unwrap())
    }

    #[test]
    fn static_route_wins_over_dynamic_route_in_either_input_order() {
        let dynamic = "src/app/api/todos/[id]/route.ts";
        let fixed = "src/app/api/todos/reset/route.ts";
        for order in [[dynamic, fixed], [fixed, dynamic]] {
            let routes = routes(&order);
            assert_eq!(
                selected(&routes, "/api/todos/reset"),
                Some(fixed),
                "{order:?}"
            );
        }
    }

    #[test]
    fn dynamic_route_wins_over_catch_all_route() {
        let dynamic = "src/app/api/todos/[id]/route.ts";
        let catch_all = "src/app/api/todos/[...slug]/route.ts";
        for order in [[dynamic, catch_all], [catch_all, dynamic]] {
            let routes = routes(&order);
            assert_eq!(
                selected(&routes, "/api/todos/reset"),
                Some(dynamic),
                "{order:?}"
            );
        }
    }

    #[test]
    fn static_route_wins_over_catch_all_route() {
        let fixed = "src/app/api/todos/reset/route.ts";
        let catch_all = "src/app/api/todos/[...slug]/route.ts";
        let routes = routes(&[catch_all, fixed]);
        assert_eq!(selected(&routes, "/api/todos/reset"), Some(fixed));
    }

    #[test]
    fn static_segment_beats_dynamic_segment_at_the_earlier_position() {
        let dynamic_first = "src/app/api/[org]/settings/route.ts";
        let static_first = "src/app/api/team/[id]/route.ts";
        let routes = routes(&[dynamic_first, static_first]);
        assert_eq!(selected(&routes, "/api/team/settings"), Some(static_first));
    }

    #[test]
    fn optional_catch_all_ranks_after_catch_all() {
        let catch_all = "src/app/api/todos/[...slug]/route.ts";
        let optional = "src/app/api/todos/[[...slug]]/route.ts";
        let routes = routes(&[catch_all, optional]);
        assert_eq!(selected(&routes, "/api/todos/reset"), Some(catch_all));
    }

    #[test]
    fn no_matching_route_returns_none() {
        let routes = routes(&["src/app/api/todos/[id]/route.ts"]);
        assert_eq!(selected(&routes, "/api/none"), None);
    }

    #[test]
    fn equal_precedence_keeps_path_order() {
        let routes = routes(&[
            "src/app/api/todos/[id]/route.ts",
            "src/app/api/todos/[slug]/route.ts",
        ]);
        assert_eq!(
            selected(&routes, "/api/todos/reset"),
            Some("src/app/api/todos/[id]/route.ts")
        );
    }
}
