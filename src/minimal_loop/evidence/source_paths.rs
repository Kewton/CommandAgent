//! Which workspace paths are source or test files, by name.

pub(super) fn looks_like_source_or_test(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
        || lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".py")
        || lower.ends_with(".rs")
        || lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".vue")
        || lower.ends_with(".svelte")
        || lower.ends_with(".lua")
        || lower.ends_with(".rb")
        || lower.ends_with(".php")
        || lower.ends_with(".swift")
        || lower.ends_with(".kt")
        || lower.ends_with(".kts")
        || lower.ends_with(".dart")
        || lower.ends_with(".md")
}

pub(crate) fn looks_like_test_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("/test/")
        || lower.starts_with("test/")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.starts_with("test_")
        || lower.ends_with("_test.py")
        || lower.ends_with("_test.rs")
}
