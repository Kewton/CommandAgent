use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::planner::profile_behavior::ProfileRuntime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportScanIssue {
    MissingModule,
    MissingExport {
        imported_name: String,
        definition_path: String,
    },
    JsxInTs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingImport {
    pub source: String,
    pub specifier: String,
    pub issue: ImportScanIssue,
    /// Sorted names the definition file exports; filled for `MissingExport` only.
    pub available_exports: Vec<String>,
}

/// Longest export list that feedback and findings spell out.
const MAX_LISTED_EXPORTS: usize = 30;

impl MissingImport {
    fn missing_module(source: &str, specifier: &str) -> Self {
        Self {
            source: source.to_string(),
            specifier: specifier.to_string(),
            issue: ImportScanIssue::MissingModule,
            available_exports: Vec::new(),
        }
    }

    fn missing_export(
        source: &str,
        specifier: &str,
        imported_name: &str,
        target: &Path,
        available_exports: Vec<String>,
    ) -> Self {
        Self {
            source: source.to_string(),
            specifier: specifier.to_string(),
            issue: ImportScanIssue::MissingExport {
                imported_name: imported_name.to_string(),
                definition_path: normalize_pathbuf(target).display().to_string(),
            },
            available_exports,
        }
    }

    fn jsx_in_ts(source: &str) -> Self {
        Self {
            source: source.to_string(),
            specifier: String::new(),
            issue: ImportScanIssue::JsxInTs,
            available_exports: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedDefinitionExcerpt {
    pub local_name: String,
    pub imported_name: String,
    pub specifier: String,
    pub definition_path: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnattachedRefCandidateElement {
    pub source: String,
    pub line: usize,
    pub tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnattachedRefDiagnostic {
    pub diagnostic: String,
    pub name: String,
    pub source: String,
    pub declaration_line: usize,
    pub candidate_elements: Vec<UnattachedRefCandidateElement>,
    pub guidance: String,
}

pub fn scan_relative_imports(root: &Path, paths: &[String]) -> anyhow::Result<Vec<MissingImport>> {
    let mut missing = Vec::new();
    for path in paths {
        if !is_source_path(path) {
            continue;
        }
        let source_path = root.join(path);
        if !source_path.is_file() {
            continue;
        }
        let content = std::fs::read_to_string(&source_path)?;
        if ts_file_contains_jsx(path, &content) {
            push_unique_missing(&mut missing, MissingImport::jsx_in_ts(path));
        }
        for specifier in extract_import_specifiers(&content) {
            let candidates = resolve_import_for_source(root, &source_path, &specifier);
            if candidates.is_empty() {
                continue;
            }
            let Some(definition_path) = candidates.iter().find(|path| path.exists()) else {
                push_unique_missing(
                    &mut missing,
                    MissingImport::missing_module(path, &specifier),
                );
                continue;
            };
            let Some(definition_file) = candidates.iter().find(|path| path.is_file()) else {
                continue;
            };
            if !definition_path.starts_with(root) || !definition_file.starts_with(root) {
                continue;
            }
            for imported_name in named_imported_symbols(&content, &specifier) {
                if missing_export_symbol(root, definition_file, &imported_name)? {
                    let definition_rel = definition_file
                        .strip_prefix(root)
                        .unwrap_or(definition_file.as_path());
                    push_unique_missing(
                        &mut missing,
                        MissingImport::missing_export(
                            path,
                            &specifier,
                            &imported_name,
                            definition_rel,
                            available_export_names(definition_file),
                        ),
                    );
                }
            }
        }
    }
    Ok(missing)
}

fn push_unique_missing(missing: &mut Vec<MissingImport>, item: MissingImport) {
    if !missing.contains(&item) {
        missing.push(item);
    }
}

pub fn imported_symbol_definition_excerpt(
    root: &Path,
    source: &str,
    local_name: &str,
) -> Option<ImportedDefinitionExcerpt> {
    let source_path = root.join(source);
    if !source_path.is_file() || !is_source_path(source) {
        return None;
    }
    let content = std::fs::read_to_string(&source_path).ok()?;
    let import = find_imported_symbol(&content, local_name)?;
    let definition_path = resolve_import_for_source(root, &source_path, &import.specifier)
        .into_iter()
        .find(|path| path.is_file())?;
    let definition_content = std::fs::read_to_string(&definition_path).ok()?;
    let excerpt = exported_definition_excerpt(&definition_content, &import.imported_name)?;
    let definition_rel = definition_path
        .strip_prefix(root)
        .ok()
        .map(normalize_pathbuf)?
        .display()
        .to_string();
    Some(ImportedDefinitionExcerpt {
        local_name: local_name.to_string(),
        imported_name: import.imported_name,
        specifier: import.specifier,
        definition_path: definition_rel,
        excerpt,
    })
}

pub(crate) fn all_route_source_files(root: &Path) -> BTreeSet<PathBuf> {
    collect_route_source_files(root)
}

pub(crate) fn nextjs_route_bound_closure(root: &Path) -> BTreeSet<PathBuf> {
    let all_source_files = all_route_source_files(root);
    let Some((project_root, project_prefix)) = nextjs_project_root(root) else {
        return all_source_files;
    };
    let entrypoints = nextjs_app_router_entrypoints(&project_root, &project_prefix);
    if entrypoints.is_empty() {
        return all_source_files;
    }

    let closure = import_closure(root, &project_root, entrypoints);
    if closure.is_empty() {
        all_source_files
    } else {
        closure
    }
}

/// `seeds` and every workspace file they reach through relative and `@/` imports.
fn import_closure(
    root: &Path,
    project_root: &Path,
    seeds: impl IntoIterator<Item = PathBuf>,
) -> BTreeSet<PathBuf> {
    let mut closure = BTreeSet::new();
    let mut stack = seeds.into_iter().collect::<Vec<_>>();
    while let Some(rel) = stack.pop() {
        if !closure.insert(rel.clone()) {
            continue;
        }
        let full = root.join(&rel);
        if !full.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&full) else {
            continue;
        };
        let Some(parent) = full.parent() else {
            continue;
        };
        for specifier in extract_import_specifiers(&content) {
            let candidates = if is_relative_specifier(&specifier) {
                resolve_route_import(parent, &specifier)
            } else if let Some(alias_path) = specifier.strip_prefix("@/") {
                resolve_workspace_alias_import(project_root, alias_path)
            } else {
                Vec::new()
            };
            for candidate in candidates {
                if !candidate.is_file() {
                    continue;
                }
                let Ok(candidate_rel) = candidate.strip_prefix(root) else {
                    continue;
                };
                stack.push(normalize_pathbuf(candidate_rel));
                break;
            }
        }
    }
    closure
}

/// Files Next.js reads by name at a project's root or under its `src/`.
fn nextjs_framework_files(project_root: &Path, prefix: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for folder in ["", "src"] {
        for name in [
            "middleware",
            "proxy",
            "instrumentation",
            "instrumentation-client",
        ] {
            for extension in ["ts", "tsx", "js", "jsx"] {
                let rel = Path::new(folder).join(format!("{name}.{extension}"));
                if project_root.join(&rel).is_file() {
                    out.push(normalize_pathbuf(&prefix.join(rel)));
                }
            }
        }
    }
    out
}

/// Scripts of a Next.js application under `root` that belong to no other
/// program there: App Router entry files, the files Next.js reads by name,
/// what only they import, and components no route reaches. The application may
/// be `root` itself or a folder directly below it. Empty when there is no App
/// Router entry file.
pub(crate) fn nextjs_application_only_sources(
    root: &Path,
    is_test: impl Fn(&str) -> bool,
) -> BTreeSet<PathBuf> {
    let mut projects = vec![(root.to_path_buf(), PathBuf::new())];
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && !should_skip_entry(&name.to_string_lossy())
        {
            projects.push((entry.path(), PathBuf::from(name)));
        }
    }
    let mut routes = BTreeSet::new();
    let mut reached = BTreeSet::new();
    for (project_root, prefix) in projects {
        let entrypoints = nextjs_app_router_entrypoints(&project_root, &prefix);
        if entrypoints.is_empty() {
            continue;
        }
        routes.extend(entrypoints.iter().cloned());
        let mut seeds = entrypoints;
        seeds.extend(nextjs_framework_files(&project_root, &prefix));
        reached.extend(import_closure(root, &project_root, seeds));
    }
    if routes.is_empty() {
        return BTreeSet::new();
    }
    let has_extension = |rel: &Path, extensions: &[&str]| {
        rel.extension()
            .is_some_and(|ext| extensions.iter().any(|candidate| ext == *candidate))
    };
    let (components, others): (Vec<PathBuf>, Vec<PathBuf>) = all_route_source_files(root)
        .into_iter()
        .partition(|rel| has_extension(rel, &["tsx", "jsx"]));
    let programs = others.into_iter().filter(|rel| {
        has_extension(rel, &["js", "ts", "mjs", "cjs"])
            && !reached.contains(rel)
            && !is_test(&rel.to_string_lossy().replace('\\', "/"))
    });
    let shared = import_closure(root, root, programs);
    reached
        .into_iter()
        .chain(components)
        .filter(|rel| has_extension(rel, &["js", "jsx", "ts", "tsx", "mjs", "cjs"]))
        .filter(|rel| routes.contains(rel) || !shared.contains(rel))
        .collect()
}

pub fn route_bound_closure(root: &Path, profile: &str) -> BTreeSet<PathBuf> {
    crate::planner::profile::resolve_profile_runtime(profile).route_bound_closure(root)
}

pub fn route_bound_unattached_ref_diagnostics(
    root: &Path,
    runtime: &dyn ProfileRuntime,
) -> Vec<UnattachedRefDiagnostic> {
    let mut diagnostics = Vec::new();
    for rel in runtime.route_bound_closure(root) {
        let rel_text = rel.to_string_lossy().replace('\\', "/");
        if !is_source_path(&rel_text) {
            continue;
        }
        let path = root.join(&rel);
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        diagnostics.extend(unattached_ref_diagnostics_for_source(&rel_text, &content));
    }
    diagnostics.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.declaration_line.cmp(&b.declaration_line))
            .then_with(|| a.name.cmp(&b.name))
    });
    diagnostics.dedup_by(|a, b| {
        a.source == b.source
            && a.declaration_line == b.declaration_line
            && a.name == b.name
            && a.candidate_elements == b.candidate_elements
    });
    diagnostics
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ImportedSymbol {
    imported_name: String,
    specifier: String,
}

fn find_imported_symbol(content: &str, local_name: &str) -> Option<ImportedSymbol> {
    for statement in import_statements(content) {
        let Some(specifier) = import_statement_specifier(&statement) else {
            continue;
        };
        let Some(head) = statement.split_once(" from ").map(|(head, _)| head) else {
            continue;
        };
        if let Some((named, _)) = head
            .split_once('{')
            .and_then(|(_, rest)| rest.split_once('}'))
        {
            for item in named.split(',') {
                let trimmed = item.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let (imported, local) = trimmed
                    .split_once(" as ")
                    .map(|(imported, local)| (imported.trim(), local.trim()))
                    .unwrap_or((trimmed, trimmed));
                if local == local_name {
                    return Some(ImportedSymbol {
                        imported_name: imported.to_string(),
                        specifier,
                    });
                }
            }
        } else {
            let default_name = head
                .trim_start_matches("import")
                .trim()
                .split(',')
                .next()
                .unwrap_or_default()
                .trim();
            if !default_name.is_empty() && default_name == local_name {
                return Some(ImportedSymbol {
                    imported_name: "default".to_string(),
                    specifier,
                });
            }
        }
    }
    None
}

fn named_imported_symbols(content: &str, specifier: &str) -> Vec<String> {
    let mut out = Vec::new();
    for statement in import_statements(content) {
        if import_statement_specifier(&statement).as_deref() != Some(specifier) {
            continue;
        }
        let Some(head) = statement.split_once(" from ").map(|(head, _)| head) else {
            continue;
        };
        let Some((named, _)) = head
            .split_once('{')
            .and_then(|(_, rest)| rest.split_once('}'))
        else {
            continue;
        };
        for item in named.split(',') {
            let Some(imported) = named_imported_symbol(item) else {
                continue;
            };
            if !out.contains(&imported) {
                out.push(imported);
            }
        }
    }
    out
}

fn named_imported_symbol(item: &str) -> Option<String> {
    let trimmed = item.trim().trim_start_matches("type ").trim();
    if trimmed.is_empty() {
        return None;
    }
    let imported = trimmed
        .split_once(" as ")
        .map(|(imported, _)| imported.trim())
        .unwrap_or(trimmed)
        .trim_start_matches("type ")
        .trim();
    is_identifier_like(imported).then(|| imported.to_string())
}

fn missing_export_symbol(
    root: &Path,
    definition_file: &Path,
    imported_name: &str,
) -> anyhow::Result<bool> {
    if !definition_file.starts_with(root) {
        return Ok(false);
    }
    let content = std::fs::read_to_string(definition_file)?;
    let Some(exports) = exported_symbols(&content) else {
        return Ok(false);
    };
    Ok(!exports.contains(imported_name))
}

pub(crate) fn available_export_names(definition_file: &Path) -> Vec<String> {
    std::fs::read_to_string(definition_file)
        .ok()
        .and_then(|content| exported_symbols(&content))
        .map(|symbols| symbols.into_iter().collect())
        .unwrap_or_default()
}

pub(crate) fn format_available_exports(definition_path: &str, exports: &[String]) -> String {
    if exports.is_empty() {
        return format!("{definition_path} exports: (none)");
    }
    let listed = exports
        .iter()
        .take(MAX_LISTED_EXPORTS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match exports.len().saturating_sub(MAX_LISTED_EXPORTS) {
        0 => format!("{definition_path} exports: {listed}"),
        more => format!("{definition_path} exports: {listed} (+{more} more)"),
    }
}

fn exported_symbols(content: &str) -> Option<BTreeSet<String>> {
    if has_export_star(content) {
        return None;
    }
    let mut symbols = BTreeSet::new();
    collect_direct_export_symbols(content, &mut symbols);
    collect_export_list_symbols(content, &mut symbols);
    if has_default_export(content) {
        symbols.insert("default".to_string());
    }
    Some(symbols)
}

fn has_export_star(content: &str) -> bool {
    Regex::new(r#"(?m)^\s*export\s*\*\s*from\s*["']"#)
        .expect("valid export-star regex")
        .is_match(content)
}

fn has_default_export(content: &str) -> bool {
    Regex::new(r#"(?m)^\s*export\s+default\b"#)
        .expect("valid default export regex")
        .is_match(content)
}

fn collect_direct_export_symbols(content: &str, symbols: &mut BTreeSet<String>) {
    let re = Regex::new(
        r#"(?m)^\s*export\s+(?:declare\s+)?(?:(?:const|let|var|class|type|interface|enum)\s+|(?:async\s+)?function\s+)([A-Za-z_$][A-Za-z0-9_$]*)\b"#,
    )
    .expect("valid direct export regex");
    for captures in re.captures_iter(content) {
        if let Some(name) = captures.get(1) {
            symbols.insert(name.as_str().to_string());
        }
    }
}

fn collect_export_list_symbols(content: &str, symbols: &mut BTreeSet<String>) {
    let re = Regex::new(r#"(?s)\bexport\s*\{([^}]*)\}"#).expect("valid export-list regex");
    for captures in re.captures_iter(content) {
        let Some(list) = captures.get(1) else {
            continue;
        };
        for item in list.as_str().split(',') {
            let Some(exported) = export_list_symbol(item) else {
                continue;
            };
            symbols.insert(exported);
        }
    }
}

fn export_list_symbol(item: &str) -> Option<String> {
    let trimmed = item.trim().trim_start_matches("type ").trim();
    if trimmed.is_empty() {
        return None;
    }
    let exported = trimmed
        .split_once(" as ")
        .map(|(_, exported)| exported.trim())
        .unwrap_or(trimmed)
        .trim_start_matches("type ")
        .trim();
    is_identifier_like(exported).then(|| exported.to_string())
}

fn unattached_ref_diagnostics_for_source(
    source: &str,
    content: &str,
) -> Vec<UnattachedRefDiagnostic> {
    let declarations = use_ref_declarations(content);
    if declarations.is_empty() {
        return Vec::new();
    }
    let candidate_elements = jsx_ref_candidate_elements(source, content);
    if candidate_elements.is_empty() {
        return Vec::new();
    }
    declarations
        .into_iter()
        .filter(|decl| ref_passed_across_boundary(content, &decl.name))
        .filter(|decl| !jsx_ref_attached(content, &decl.name))
        .map(|decl| {
            let first = candidate_elements
                .first()
                .expect("candidate_elements checked non-empty");
            let guidance = format!(
                "attach ref={{{}}} to the <{}> at {}:{}",
                decl.name,
                first.tag,
                display_basename(&first.source),
                first.line
            );
            UnattachedRefDiagnostic {
                diagnostic: format!("unattached_ref:{}", decl.name),
                name: decl.name,
                source: source.to_string(),
                declaration_line: decl.line,
                candidate_elements: candidate_elements.clone(),
                guidance,
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UseRefDeclaration {
    name: String,
    line: usize,
}

fn use_ref_declarations(content: &str) -> Vec<UseRefDeclaration> {
    let re = Regex::new(
        r#"\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:React\.)?useRef(?:\s*<[^;\n=]+>)?\s*\("#,
    )
    .expect("valid useRef declaration regex");
    re.captures_iter(content)
        .filter_map(|captures| {
            let whole = captures.get(0)?;
            let name = captures.get(1)?.as_str().to_string();
            Some(UseRefDeclaration {
                name,
                line: line_number_at(content, whole.start()),
            })
        })
        .collect()
}

fn ref_passed_across_boundary(content: &str, name: &str) -> bool {
    let escaped = regex::escape(name);
    let call = Regex::new(&format!(
        r#"\b(?:use[A-Za-z0-9_$]*|[A-Z][A-Za-z0-9_$]*)\s*\([^;\n{{}})]*\b{escaped}\b[^;\n{{}})]*\)"#
    ))
    .expect("valid ref call regex");
    if call.is_match(content) {
        return true;
    }
    let component_prop = Regex::new(&format!(
        r#"(?is)<[A-Z][A-Za-z0-9_.$]*\b[^>]*\b[A-Za-z_$][A-Za-z0-9_$-]*\s*=\s*\{{\s*{escaped}\s*\}}"#
    ))
    .expect("valid component prop regex");
    component_prop.is_match(content)
}

fn jsx_ref_attached(content: &str, name: &str) -> bool {
    let escaped = regex::escape(name);
    Regex::new(&format!(r#"\bref\s*=\s*\{{\s*{escaped}\s*\}}"#))
        .expect("valid jsx ref regex")
        .is_match(content)
}

fn jsx_ref_candidate_elements(source: &str, content: &str) -> Vec<UnattachedRefCandidateElement> {
    let re = Regex::new(r#"(?is)<(canvas|video|input)\b([^>]*)>"#)
        .expect("valid JSX ref candidate regex");
    let ref_re = Regex::new(r#"(?i)\bref\s*="#).expect("valid JSX ref attribute regex");
    let mut candidates = re
        .captures_iter(content)
        .filter_map(|captures| {
            let whole = captures.get(0)?;
            let tag = captures.get(1)?.as_str().to_ascii_lowercase();
            let attrs = captures.get(2).map_or("", |m| m.as_str());
            (!ref_re.is_match(attrs)).then(|| UnattachedRefCandidateElement {
                source: source.to_string(),
                line: line_number_at(content, whole.start()),
                tag,
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        element_priority(&a.tag)
            .cmp(&element_priority(&b.tag))
            .then_with(|| a.line.cmp(&b.line))
    });
    candidates
}

fn element_priority(tag: &str) -> usize {
    match tag {
        "canvas" => 0,
        "video" => 1,
        "input" => 2,
        _ => 3,
    }
}

fn line_number_at(content: &str, byte_offset: usize) -> usize {
    content[..byte_offset.min(content.len())]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1
}

fn display_basename(source: &str) -> String {
    Path::new(source)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(source)
        .to_string()
}

fn import_statements(content: &str) -> Vec<String> {
    content
        .split(';')
        .filter_map(|part| {
            let trimmed = part.trim();
            (trimmed.starts_with("import ") && trimmed.contains(" from "))
                .then(|| trimmed.to_string())
        })
        .collect()
}

fn import_statement_specifier(statement: &str) -> Option<String> {
    let (_, rest) = statement.rsplit_once(" from ")?;
    let trimmed = rest.trim();
    let quote = trimmed.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let rest = &trimmed[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

pub(crate) fn resolve_import_for_source(
    root: &Path,
    source_path: &Path,
    specifier: &str,
) -> Vec<PathBuf> {
    let Some(parent) = source_path.parent() else {
        return Vec::new();
    };
    if is_relative_specifier(specifier) {
        return resolve_import(parent, specifier);
    }
    if let Some(alias_path) = specifier.strip_prefix("@/")
        && let Some((project_root, _)) = nextjs_project_root(root)
    {
        return resolve_workspace_alias_import(&project_root, alias_path);
    }
    Vec::new()
}

fn exported_definition_excerpt(content: &str, symbol: &str) -> Option<String> {
    let lines = content.lines().collect::<Vec<_>>();
    if let Some(excerpt) = exported_class_api_surface_excerpt(&lines, symbol) {
        return Some(excerpt);
    }
    if let Some(excerpt) = exported_interface_api_surface_excerpt(&lines, symbol) {
        return Some(excerpt);
    }
    if let Some(excerpt) = exported_object_literal_api_surface_excerpt(&lines, symbol) {
        return Some(excerpt);
    }
    let start = find_exported_definition_start(&lines, symbol)?;
    let end = bounded_definition_end(&lines, start);
    let bounded = lines[start..end].join("\n");
    if bounded.contains("return {") {
        return Some(bounded);
    }
    exported_function_return_object_api_surface_excerpt(&lines, symbol, start).or(Some(bounded))
}

fn find_exported_definition_start(lines: &[&str], symbol: &str) -> Option<usize> {
    lines.iter().position(|line| {
        let trimmed = line.trim_start();
        let function = format!("export function {symbol}");
        let async_function = format!("export async function {symbol}");
        let const_export = format!("export const {symbol}");
        let class_export = format!("export class {symbol}");
        let interface_export = format!("export interface {symbol}");
        let type_export = format!("export type {symbol}");
        let named_default = if symbol == "default" {
            trimmed.starts_with("export default function")
                || trimmed.starts_with("export default async function")
        } else {
            false
        };
        trimmed.starts_with(&function)
            || trimmed.starts_with(&async_function)
            || trimmed.starts_with(&const_export)
            || trimmed.starts_with(&class_export)
            || trimmed.starts_with(&interface_export)
            || trimmed.starts_with(&type_export)
            || named_default
    })
}

fn exported_class_api_surface_excerpt(lines: &[&str], symbol: &str) -> Option<String> {
    let start = lines.iter().position(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with(&format!("export class {symbol} "))
            || trimmed.starts_with(&format!("export class {symbol}{{"))
            || trimmed.starts_with(&format!("export class {symbol}<"))
    })?;
    let mut out = vec![format!("Public API surface for `{symbol}`:")];
    out.push(lines[start].trim().trim_end_matches('{').trim().to_string() + " {");
    let mut depth = 0isize;
    let mut seen_open = false;
    for line in lines.iter().skip(start) {
        let trimmed = line.trim();
        let member_depth = depth;
        if seen_open
            && member_depth == 1
            && let Some(signature) = class_member_signature(trimmed)
        {
            out.push(format!("  {signature}"));
            if out.len() >= 31 {
                break;
            }
        }
        for ch in trimmed.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    seen_open = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if seen_open && depth <= 0 {
            break;
        }
    }
    if out.len() <= 2 {
        return None;
    }
    out.push("}".to_string());
    Some(out.join("\n"))
}

fn class_member_signature(line: &str) -> Option<String> {
    if line.is_empty()
        || line.starts_with("//")
        || line.starts_with('*')
        || line.starts_with("constructor")
        || line.starts_with("private ")
        || line.starts_with("protected ")
        || line.starts_with('#')
    {
        return None;
    }
    let publicish = line.starts_with("public ")
        || line.starts_with("async ")
        || line.starts_with("static ")
        || line.starts_with("readonly ")
        || line
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_' || ch == '$');
    if !publicish {
        return None;
    }
    let signature = line
        .split_once('{')
        .map(|(head, _)| head)
        .unwrap_or(line)
        .trim()
        .trim_end_matches(';')
        .trim_end_matches(',')
        .trim();
    (!signature.is_empty()
        && (signature.contains('(') || signature.contains(':') || signature.contains('=')))
    .then(|| format!("{signature};"))
}

fn exported_interface_api_surface_excerpt(lines: &[&str], symbol: &str) -> Option<String> {
    let start = lines.iter().position(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with(&format!("export interface {symbol} "))
            || trimmed.starts_with(&format!("export interface {symbol}{{"))
            || trimmed.starts_with(&format!("export interface {symbol}<"))
    })?;
    let end = bounded_definition_end(lines, start);
    let mut out = vec![format!("Public API surface for `{symbol}`:")];
    for line in lines[start..end].iter().take(30) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        out.push(trimmed.to_string());
        if out.len() >= 31 {
            break;
        }
    }
    (out.len() > 1).then(|| out.join("\n"))
}

fn exported_object_literal_api_surface_excerpt(lines: &[&str], symbol: &str) -> Option<String> {
    let start = lines.iter().position(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with(&format!("export const {symbol} = {{"))
            || trimmed.starts_with(&format!("export let {symbol} = {{"))
            || trimmed.starts_with(&format!("export var {symbol} = {{"))
    })?;
    let mut out = vec![format!("Public API surface for `{symbol}`:")];
    out.push(lines[start].trim().to_string());
    let mut depth = 0isize;
    let mut seen_open = false;
    for line in lines.iter().skip(start + 1) {
        let trimmed = line.trim();
        for ch in trimmed.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    seen_open = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if !seen_open {
            depth = 1;
            seen_open = true;
        }
        if depth <= 0 {
            break;
        }
        if let Some(signature) = object_member_signature(trimmed) {
            out.push(format!("  {signature}"));
            if out.len() >= 31 {
                break;
            }
        }
    }
    if out.len() <= 2 {
        return None;
    }
    out.push("}".to_string());
    Some(out.join("\n"))
}

fn exported_function_return_object_api_surface_excerpt(
    lines: &[&str],
    symbol: &str,
    start: usize,
) -> Option<String> {
    let first = lines.get(start)?.trim_start();
    if !(first.starts_with(&format!("export function {symbol}"))
        || first.starts_with(&format!("export async function {symbol}")))
    {
        return None;
    }
    let signature = first
        .split_once('{')
        .map(|(head, _)| format!("{} {{", head.trim_end()))
        .unwrap_or_else(|| first.to_string());

    let mut function_depth = 0isize;
    let mut seen_function_open = false;
    for (index, line) in lines.iter().enumerate().skip(start) {
        let trimmed = line.trim();
        if seen_function_open && function_depth == 1 && trimmed.starts_with("return {") {
            return function_return_object_surface(lines, symbol, &signature, index);
        }
        for ch in trimmed.chars() {
            match ch {
                '{' => {
                    function_depth += 1;
                    seen_function_open = true;
                }
                '}' => function_depth -= 1,
                _ => {}
            }
        }
        if seen_function_open && function_depth <= 0 {
            break;
        }
    }
    None
}

fn function_return_object_surface(
    lines: &[&str],
    symbol: &str,
    signature: &str,
    return_index: usize,
) -> Option<String> {
    let mut out = vec![
        format!("Public API surface for `{symbol}`:"),
        signature.to_string(),
        "  return {".to_string(),
    ];
    let mut object_depth = 0isize;
    let mut seen_object_open = false;
    for line in lines.iter().skip(return_index) {
        let trimmed = line.trim();
        if seen_object_open
            && object_depth == 1
            && let Some(signature) = object_member_signature(trimmed.trim_end_matches(';'))
        {
            out.push(format!("    {signature}"));
            if out.len() >= 33 {
                break;
            }
        }
        for ch in trimmed.chars() {
            match ch {
                '{' => {
                    object_depth += 1;
                    seen_object_open = true;
                }
                '}' => object_depth -= 1,
                _ => {}
            }
        }
        if seen_object_open && object_depth <= 0 {
            break;
        }
    }
    if out.len() <= 3 {
        return None;
    }
    out.push("  }".to_string());
    out.push("}".to_string());
    Some(out.join("\n"))
}

fn object_member_signature(line: &str) -> Option<String> {
    if line.is_empty() || line.starts_with("//") || line.starts_with("...") {
        return None;
    }
    let signature = line
        .split_once('{')
        .map(|(head, _)| format!("{} {{ ... }}", head.trim()))
        .unwrap_or_else(|| line.to_string())
        .trim()
        .trim_end_matches(',')
        .trim()
        .to_string();
    (!signature.is_empty()
        && (signature.contains('(') || signature.contains(':') || is_identifier_like(&signature)))
    .then_some(signature)
}

fn is_identifier_like(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

fn bounded_definition_end(lines: &[&str], start: usize) -> usize {
    let max_end = (start + 25).min(lines.len());
    let mut brace_depth = 0isize;
    let mut seen_open_brace = false;
    for (offset, line) in lines[start..max_end].iter().enumerate() {
        for ch in line.chars() {
            match ch {
                '{' => {
                    brace_depth += 1;
                    seen_open_brace = true;
                }
                '}' => {
                    brace_depth -= 1;
                }
                _ => {}
            }
        }
        if seen_open_brace && brace_depth <= 0 {
            return start + offset + 1;
        }
    }
    max_end
}

pub(crate) fn extract_import_specifiers(content: &str) -> Vec<String> {
    let patterns = [
        r#"(?m)(?:import|export)\s+(?:type\s+)?[^;]*?\s+from\s*["']([^"']+)["']"#,
        r#"(?m)import\s*["']([^"']+)["']"#,
        r#"(?m)import\s*\(\s*["']([^"']+)["']\s*\)"#,
        r#"(?m)require\s*\(\s*["']([^"']+)["']\s*\)"#,
    ];
    let mut out = Vec::new();
    for pattern in patterns {
        let re = Regex::new(pattern).expect("valid import regex");
        for captures in re.captures_iter(content) {
            if let Some(value) = captures.get(1) {
                out.push(value.as_str().to_string());
            }
        }
    }
    out
}

fn resolve_import(parent: &Path, specifier: &str) -> Vec<PathBuf> {
    let base = parent.join(specifier);
    let mut candidates = vec![base.clone()];
    for ext in ["ts", "tsx", "js", "jsx", "json", "css"] {
        candidates.push(base.with_extension(ext));
    }
    for ext in ["ts", "tsx", "js", "jsx", "json", "css"] {
        candidates.push(base.join(format!("index.{ext}")));
    }
    candidates
}

pub(crate) fn resolve_route_import(parent: &Path, specifier: &str) -> Vec<PathBuf> {
    let base = parent.join(specifier);
    let mut candidates = vec![base.clone()];
    for ext in ["tsx", "ts", "jsx", "js", "css"] {
        candidates.push(base.with_extension(ext));
    }
    for ext in ["tsx", "ts", "jsx", "js", "css"] {
        candidates.push(base.join(format!("index.{ext}")));
    }
    candidates
}

pub(crate) fn resolve_workspace_alias_import(project_root: &Path, specifier: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for base in [
        project_root.join("src").join(specifier),
        project_root.join(specifier),
    ] {
        candidates.extend(resolve_import(
            base.parent().unwrap_or(project_root),
            base.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default(),
        ));
    }
    candidates
}

fn collect_route_source_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if should_skip_entry(&name) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file()
                && let Ok(rel) = path.strip_prefix(root)
                && is_route_source_path(rel)
            {
                out.insert(normalize_pathbuf(rel));
            }
        }
    }
    out
}

pub(crate) fn nextjs_project_root(root: &Path) -> Option<(PathBuf, PathBuf)> {
    if root.join("package.json").is_file()
        || root.join("src/app").is_dir()
        || root.join("app").is_dir()
    {
        return Some((root.to_path_buf(), PathBuf::new()));
    }
    let mut nested = Vec::new();
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() || entry.path().join("node_modules").is_dir() {
            continue;
        }
        if entry.path().join("package.json").is_file() {
            nested.push((entry.path(), PathBuf::from(entry.file_name())));
        }
    }
    (nested.len() == 1).then(|| nested.remove(0))
}

fn nextjs_app_router_entrypoints(project_root: &Path, project_prefix: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for app_dir in ["src/app", "app"] {
        collect_nextjs_app_router_entrypoints(
            project_root,
            project_prefix,
            Path::new(app_dir),
            &mut out,
        );
    }
    out
}

fn collect_nextjs_app_router_entrypoints(
    project_root: &Path,
    project_prefix: &Path,
    app_dir: &Path,
    out: &mut Vec<PathBuf>,
) {
    let absolute = project_root.join(app_dir);
    if !absolute.is_dir() {
        return;
    }
    let mut stack = vec![absolute];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !matches!(
                file_name.as_str(),
                "page.tsx"
                    | "page.ts"
                    | "page.jsx"
                    | "page.js"
                    | "layout.tsx"
                    | "layout.ts"
                    | "layout.jsx"
                    | "layout.js"
                    | "route.tsx"
                    | "route.ts"
                    | "route.jsx"
                    | "route.js"
            ) {
                continue;
            }
            let Ok(project_rel) = path.strip_prefix(project_root) else {
                continue;
            };
            out.push(normalize_pathbuf(&project_prefix.join(project_rel)));
        }
    }
}

pub(crate) fn is_relative_specifier(value: &str) -> bool {
    value.starts_with("./") || value.starts_with("../")
}

fn is_source_path(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|ext| {
        matches!(
            ext.to_str().unwrap_or_default(),
            "js" | "jsx" | "ts" | "tsx"
        )
    })
}

fn ts_file_contains_jsx(path: &str, content: &str) -> bool {
    let path = Path::new(path);
    if path.extension().and_then(|ext| ext.to_str()) != Some("ts") {
        return false;
    }
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".d.ts"))
    {
        return false;
    }
    CONSERVATIVE_JSX_PATTERNS
        .iter()
        .any(|re| re.is_match(content))
}

static CONSERVATIVE_JSX_PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    let tag = r#"<(?:[A-Z][A-Za-z0-9_.]{1,}|[a-z][a-z0-9-]*)(?:\s[^>]*|/?>)"#;
    [
        Regex::new(&format!(r#"(?s)\breturn\s*\(?\s*{tag}"#)).expect("valid return JSX regex"),
        Regex::new(&format!(r#"(?s)=>\s*\(?\s*{tag}"#)).expect("valid arrow JSX regex"),
        Regex::new(&format!(r#"(?s)=\s*\(\s*{tag}"#)).expect("valid assigned JSX regex"),
    ]
});

fn is_route_source_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        matches!(
            ext.to_str().unwrap_or_default(),
            "tsx" | "ts" | "jsx" | "js" | "mjs" | "cjs" | "css" | "py" | "rs" | "md"
        )
    })
}

fn should_skip_entry(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".commandagent"
            | ".anvil"
            | "target"
            | "node_modules"
            | ".next"
            | "dist"
            | "build"
    )
}

pub fn format_missing_import_feedback(missing: &[MissingImport]) -> String {
    let entries = missing
        .iter()
        .map(format_missing_import_feedback_entry)
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "One or more source import checks failed. Fix missing modules, missing exports, or JSX-in-.ts files before final response:\n{entries}"
    )
}

fn format_missing_import_feedback_entry(item: &MissingImport) -> String {
    match &item.issue {
        ImportScanIssue::MissingModule => {
            format!("- {} imports missing `{}`", item.source, item.specifier)
        }
        ImportScanIssue::MissingExport {
            imported_name,
            definition_path,
        } => format!(
            "- {} imports `{{ {} }}` from `{}`, but {} does not export `{}`. Export it or correct the import name. {}",
            item.source,
            imported_name,
            item.specifier,
            definition_path,
            imported_name,
            format_available_exports(definition_path, &item.available_exports)
        ),
        ImportScanIssue::JsxInTs => format!(
            "- {} contains JSX in a .ts file. Rename it to .tsx or remove JSX.",
            item.source
        ),
    }
}

pub fn missing_import_target_path(root: &Path, missing: &MissingImport) -> Option<PathBuf> {
    if !matches!(missing.issue, ImportScanIssue::MissingModule) {
        return None;
    }
    let source_path = root.join(&missing.source);
    let parent = source_path.parent().unwrap_or(root);
    let target = normalize_joined_path(&parent.join(&missing.specifier));
    target.starts_with(root).then_some(target)
}

pub fn missing_import_target_rel(root: &Path, missing: &MissingImport) -> Option<String> {
    let target = missing_import_target_path(root, missing)?;
    target
        .strip_prefix(root)
        .ok()
        .map(|path| path.display().to_string())
}

pub fn format_missing_import_findings(root: &Path, missing: &[MissingImport]) -> Vec<String> {
    missing
        .iter()
        .map(|item| match &item.issue {
            ImportScanIssue::MissingModule => match missing_import_target_rel(root, item) {
                Some(target) => format!(
                    "{} imports {} which does not exist - create {}",
                    item.source, item.specifier, target
                ),
                None => format!(
                    "{} imports {} which does not exist",
                    item.source, item.specifier
                ),
            },
            ImportScanIssue::MissingExport {
                imported_name,
                definition_path,
            } => format!(
                "{} imports {{{}}} from {} but {} does not export {} - export {} or correct the import ({})",
                item.source,
                imported_name,
                item.specifier,
                definition_path,
                imported_name,
                imported_name,
                format_available_exports(definition_path, &item.available_exports)
            ),
            ImportScanIssue::JsxInTs => format!(
                "{} contains JSX but has a .ts extension - rename it to .tsx or remove JSX",
                item.source
            ),
        })
        .collect()
}

fn normalize_joined_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

pub(crate) fn normalize_pathbuf(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_import_scanner_resolves_tsx_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"import Widget from "./Widget";"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/Widget.tsx"),
            "export default function Widget(){}",
        )
        .unwrap();
        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();
        assert!(missing.is_empty());
    }

    #[test]
    fn relative_import_scanner_resolves_index_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/widgets")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"export { Widget } from "./widgets";"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/widgets/index.ts"),
            "export const Widget = 1;",
        )
        .unwrap();
        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();
        assert!(missing.is_empty());
    }

    #[test]
    fn import_scanner_ignores_package_imports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"import React from "react";"#,
        )
        .unwrap();
        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();
        assert!(missing.is_empty());
    }

    #[test]
    fn import_scanner_reports_missing_nextjs_workspace_alias() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#"import { readTasks } from "@/lib/tasks";"#,
        )
        .unwrap();

        let missing = scan_relative_imports(dir.path(), &["src/app/page.tsx".to_string()]).unwrap();

        assert_eq!(
            missing,
            vec![MissingImport::missing_module(
                "src/app/page.tsx",
                "@/lib/tasks"
            )]
        );
        assert!(format_missing_import_feedback(&missing).contains("@/lib/tasks"));
    }

    #[test]
    fn import_scanner_accepts_existing_nextjs_workspace_alias() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::create_dir_all(dir.path().join("src/lib")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#"import { readTasks } from "@/lib/tasks";"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/lib/tasks.ts"),
            "export const readTasks = () => [];",
        )
        .unwrap();

        let missing = scan_relative_imports(dir.path(), &["src/app/page.tsx".to_string()]).unwrap();

        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn route_bound_unattached_ref_finds_hook_argument_canvas_missing_ref() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#""use client";
import { useRef } from "react";
import { useGame } from "./useGame";

export default function Page() {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  useGame(canvasRef);
  return (
    <main>
      <button>Start</button>
      <canvas width={800} height={600} />
    </main>
  );
}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app/useGame.ts"),
            "export function useGame(_: unknown) {}\n",
        )
        .unwrap();

        let diagnostics = route_bound_unattached_ref_diagnostics(
            dir.path(),
            crate::planner::profile::resolve_profile_runtime("nextjs"),
        );

        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.diagnostic, "unattached_ref:canvasRef");
        assert_eq!(diagnostic.source, "src/app/page.tsx");
        assert_eq!(diagnostic.declaration_line, 6);
        assert_eq!(diagnostic.candidate_elements[0].tag, "canvas");
        assert_eq!(diagnostic.candidate_elements[0].line, 11);
        assert_eq!(
            diagnostic.guidance,
            "attach ref={canvasRef} to the <canvas> at page.tsx:11"
        );
    }

    #[test]
    fn route_bound_unattached_ref_ignores_attached_ref() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#""use client";
import { useRef } from "react";
import { useGame } from "./useGame";
export default function Page() {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  useGame(canvasRef);
  return <canvas ref={canvasRef} width={800} height={600} />;
}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app/useGame.ts"),
            "export function useGame(_: unknown) {}\n",
        )
        .unwrap();

        assert!(
            route_bound_unattached_ref_diagnostics(
                dir.path(),
                crate::planner::profile::resolve_profile_runtime("nextjs"),
            )
            .is_empty()
        );
    }

    #[test]
    fn relative_import_scanner_resolves_css_and_json_imports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"import "./globals.css"; const cfg = require("./config.json");"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("src/globals.css"), "body{}").unwrap();
        std::fs::write(dir.path().join("src/config.json"), "{}").unwrap();
        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();
        assert!(missing.is_empty());
    }

    #[test]
    fn missing_relative_import_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"import Widget from "./Widget";"#,
        )
        .unwrap();
        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();
        assert_eq!(
            missing,
            vec![MissingImport {
                source: "src/page.tsx".to_string(),
                specifier: "./Widget".to_string(),
                issue: ImportScanIssue::MissingModule,
                available_exports: Vec::new()
            }]
        );
    }

    #[test]
    fn named_import_missing_export_is_reported_and_clears_after_export_added() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/SpaceInvaders.tsx"),
            r#"import type { GameState } from "./game-engine";
import { CANVAS_W } from "./game-engine";
export default function SpaceInvaders(){ return CANVAS_W; }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/game-engine.ts"),
            "export const CANVAS_H = 600;\n",
        )
        .unwrap();

        let missing =
            scan_relative_imports(dir.path(), &["src/SpaceInvaders.tsx".to_string()]).unwrap();

        assert_eq!(missing.len(), 2, "{missing:?}");
        assert!(missing.iter().any(|item| matches!(
            &item.issue,
            ImportScanIssue::MissingExport { imported_name, definition_path }
                if imported_name == "GameState" && definition_path == "src/game-engine.ts"
        )));
        assert!(missing.iter().any(|item| matches!(
            &item.issue,
            ImportScanIssue::MissingExport { imported_name, definition_path }
                if imported_name == "CANVAS_W" && definition_path == "src/game-engine.ts"
        )));
        assert_eq!(
            missing_import_target_rel(dir.path(), &missing[0]).as_deref(),
            None
        );
        assert!(
            format_missing_import_feedback(&missing).contains("does not export `CANVAS_W`"),
            "{missing:?}"
        );

        std::fs::write(
            dir.path().join("src/game-engine.ts"),
            "export type GameState = { running: boolean };\nexport const CANVAS_W = 800;\n",
        )
        .unwrap();
        let missing =
            scan_relative_imports(dir.path(), &["src/SpaceInvaders.tsx".to_string()]).unwrap();
        assert!(missing.is_empty(), "{missing:?}");
    }

    fn write_notes_project(dir: &Path, notes_ts: &str) {
        std::fs::create_dir_all(dir.join("src/app/api/notes")).unwrap();
        std::fs::create_dir_all(dir.join("src/lib")).unwrap();
        std::fs::write(
            dir.join("src/app/api/notes/route.ts"),
            "import { listNotes, createNote } from '@/lib/notes';\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/lib/notes.ts"), notes_ts).unwrap();
    }

    #[test]
    fn missing_export_feedback_and_findings_list_available_exports() {
        let dir = tempfile::tempdir().unwrap();
        let mut notes = "// filler\n".repeat(25);
        notes.push_str("export async function getNotes() {}\n");
        notes.push_str("export async function saveNote() {}\n");
        notes.push_str("export async function deleteNote() {}\n");
        write_notes_project(dir.path(), &notes);

        let missing =
            scan_relative_imports(dir.path(), &["src/app/api/notes/route.ts".to_string()]).unwrap();

        assert_eq!(missing.len(), 2, "{missing:?}");
        let expected = "src/lib/notes.ts exports: deleteNote, getNotes, saveNote";
        let feedback = format_missing_import_feedback(&missing);
        assert_eq!(feedback.matches(expected).count(), 2, "{feedback}");
        let findings = format_missing_import_findings(dir.path(), &missing);
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(
            findings.iter().all(|finding| finding.contains(expected)),
            "{findings:?}"
        );
    }

    #[test]
    fn missing_export_list_is_capped_with_remaining_count() {
        let dir = tempfile::tempdir().unwrap();
        let notes = (0..33)
            .map(|index| format!("export const name{index:02} = {index};\n"))
            .collect::<String>();
        write_notes_project(dir.path(), &notes);

        let missing =
            scan_relative_imports(dir.path(), &["src/app/api/notes/route.ts".to_string()]).unwrap();

        let feedback = format_missing_import_feedback(&missing);
        assert!(feedback.contains("name29 (+3 more)"), "{feedback}");
        assert!(!feedback.contains("name30"), "{feedback}");
        let findings = format_missing_import_findings(dir.path(), &missing);
        assert!(
            findings
                .iter()
                .all(|finding| finding.contains("name29 (+3 more)")),
            "{findings:?}"
        );
    }

    #[test]
    fn missing_export_list_is_not_truncated_at_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let notes = (0..30)
            .map(|index| format!("export const name{index:02} = {index};\n"))
            .collect::<String>();
        write_notes_project(dir.path(), &notes);

        let missing =
            scan_relative_imports(dir.path(), &["src/app/api/notes/route.ts".to_string()]).unwrap();

        let feedback = format_missing_import_feedback(&missing);
        assert!(feedback.contains("name29"), "{feedback}");
        assert!(!feedback.contains("more)"), "{feedback}");
    }

    #[test]
    fn export_star_definition_file_is_not_missing_and_lists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write_notes_project(
            dir.path(),
            "export * from './other';\nexport const getNotes = 1;\n",
        );

        let missing =
            scan_relative_imports(dir.path(), &["src/app/api/notes/route.ts".to_string()]).unwrap();

        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn named_export_collection_accepts_export_list_and_const_forms() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"import { CANVAS_W, CANVAS_H } from "./game-engine";"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/game-engine.ts"),
            "const CANVAS_W = 800;\nexport { CANVAS_W };\nexport const CANVAS_H = 600;\n",
        )
        .unwrap();

        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();

        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn named_export_scan_skips_export_star_modules_to_avoid_false_positive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/page.tsx"),
            r#"import { CANVAS_W } from "./game-engine";"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/game-engine.ts"),
            r#"export * from "./constants";"#,
        )
        .unwrap();

        let missing = scan_relative_imports(dir.path(), &["src/page.tsx".to_string()]).unwrap();

        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn ts_file_with_jsx_is_reported_but_generics_and_tsx_are_allowed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(
            dir.path().join("src/app/game-engine.ts"),
            "export function GameView(){ return <div data-testid=\"game\" />; }\n",
        )
        .unwrap();

        let missing =
            scan_relative_imports(dir.path(), &["src/app/game-engine.ts".to_string()]).unwrap();

        assert_eq!(missing.len(), 1, "{missing:?}");
        assert!(matches!(missing[0].issue, ImportScanIssue::JsxInTs));
        assert!(
            format_missing_import_findings(dir.path(), &missing)[0]
                .contains("rename it to .tsx or remove JSX"),
            "{missing:?}"
        );

        std::fs::write(
            dir.path().join("src/app/game-engine.ts"),
            "const f = <T,>(x: T) => x;\ntype Registry = Map<string, number>;\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app/view.tsx"),
            "export function View(){ return <div />; }\n",
        )
        .unwrap();
        let missing = scan_relative_imports(
            dir.path(),
            &[
                "src/app/game-engine.ts".to_string(),
                "src/app/view.tsx".to_string(),
            ],
        )
        .unwrap();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn missing_import_target_rel_resolves_relative_css_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(
            dir.path().join("src/app/layout.tsx"),
            r#"import "./globals.css";"#,
        )
        .unwrap();
        let missing =
            scan_relative_imports(dir.path(), &["src/app/layout.tsx".to_string()]).unwrap();

        assert_eq!(
            missing_import_target_rel(dir.path(), &missing[0]).as_deref(),
            Some("src/app/globals.css")
        );
        assert_eq!(
            format_missing_import_findings(dir.path(), &missing),
            vec![
                "src/app/layout.tsx imports ./globals.css which does not exist - create src/app/globals.css"
            ]
        );
    }

    #[test]
    fn route_bound_closure_follows_relative_imports_from_next_app_routes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::create_dir_all(dir.path().join("src/components")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#"import SpaceInvaders from "../components/SpaceInvaders"; export default function Page(){ return <SpaceInvaders/>; }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/components/SpaceInvaders.tsx"),
            "export default function SpaceInvaders(){ return <canvas/>; }",
        )
        .unwrap();

        let closure = route_bound_closure(dir.path(), "nextjs");

        assert!(closure.contains(Path::new("src/app/page.tsx")));
        assert!(closure.contains(Path::new("src/components/SpaceInvaders.tsx")));
    }

    #[test]
    fn route_bound_closure_resolves_workspace_alias_imports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::create_dir_all(dir.path().join("src/components")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#"import SpaceInvaders from "@/components/SpaceInvaders"; export default function Page(){ return <SpaceInvaders/>; }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/components/SpaceInvaders.tsx"),
            "export default function SpaceInvaders(){ return <canvas/>; }",
        )
        .unwrap();

        let closure = route_bound_closure(dir.path(), "nextjs");

        assert!(closure.contains(Path::new("src/components/SpaceInvaders.tsx")));
    }

    #[test]
    fn route_bound_closure_includes_nextjs_api_routes_and_imports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app/api/tasks")).unwrap();
        std::fs::create_dir_all(dir.path().join("src/lib")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/api/tasks/route.ts"),
            r#"import { writeTasks } from "@/lib/tasks"; export async function POST(){ await writeTasks([]); return Response.json([]); }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/lib/tasks.ts"),
            r#"import { writeFile } from "fs/promises"; export async function writeTasks(tasks: unknown[]){ await writeFile("tasks.json", JSON.stringify(tasks)); }"#,
        )
        .unwrap();

        let closure = route_bound_closure(dir.path(), "nextjs");

        assert!(closure.contains(Path::new("src/app/api/tasks/route.ts")));
        assert!(closure.contains(Path::new("src/lib/tasks.ts")));
    }

    #[test]
    fn route_bound_closure_respects_nested_next_project_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("space-invaders");
        std::fs::create_dir_all(app.join("src/app")).unwrap();
        std::fs::create_dir_all(app.join("src/components")).unwrap();
        std::fs::write(app.join("package.json"), "{}").unwrap();
        std::fs::write(
            app.join("src/app/page.tsx"),
            r#"import SpaceInvaders from "@/components/SpaceInvaders"; export default function Page(){ return <SpaceInvaders/>; }"#,
        )
        .unwrap();
        std::fs::write(
            app.join("src/components/SpaceInvaders.tsx"),
            "export default function SpaceInvaders(){ return <canvas/>; }",
        )
        .unwrap();

        let closure = route_bound_closure(dir.path(), "nextjs");

        assert!(closure.contains(Path::new("space-invaders/src/app/page.tsx")));
        assert!(closure.contains(Path::new("space-invaders/src/components/SpaceInvaders.tsx")));
    }

    #[test]
    fn route_bound_closure_fail_open_keeps_unparsable_imported_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            r#"import Broken from "./Broken"; export default function Page(){ return <Broken/>; }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app/Broken.tsx"),
            "import ???\nexport default function Broken(){ return <button/>; }",
        )
        .unwrap();

        let closure = route_bound_closure(dir.path(), "nextjs");

        assert!(closure.contains(Path::new("src/app/Broken.tsx")));
    }
}
