use std::collections::{BTreeSet, HashMap};

use super::freeze::{
    FrozenBindingResolution, bound_case_from_example, freeze_resolved_binding, invalid_bound_case,
};
use super::*;

/// Upper bound for the total input of one README example read from regular
/// files (`< file` or `cat file ...`). README examples are small human-written
/// samples; this bound keeps large input from entering probe evidence.
pub(super) const MAX_EXAMPLE_STDIN_INPUT_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExampleResult {
    Matched,
    Mismatched,
    NotVerified,
    UsageOnly,
    P3Line,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LineKind {
    ReadInvocation,
    UnreadableInvocation(String),
    NamePathArgument,
    Other,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedComment {
    pub(super) line: usize,
    pub(super) body: String,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedExample {
    pub(super) line: usize,
    pub(super) source: String,
    pub(super) raw: String,
    pub(super) invocation: Option<Invocation>,
    pub(super) args: Vec<String>,
    pub(super) stdin: Option<String>,
    pub(super) expected: Vec<String>,
    pub(super) comments: Vec<ResolvedComment>,
    pub(super) unreadable: Option<String>,
    result: ExampleResult,
    pub(super) strict: bool,
    pub(super) p3: bool,
    output_context: bool,
    shell_next_fence: bool,
    fence_location: Option<String>,
    pub(super) from_output_region: bool,
    unowned_lines: Vec<String>,
    owned_lines: Vec<String>,
}

impl ResolvedExample {
    fn new(source: &str, line: usize, raw: String) -> Self {
        Self {
            line,
            source: source.to_string(),
            raw,
            invocation: None,
            args: Vec::new(),
            stdin: None,
            expected: Vec::new(),
            comments: Vec::new(),
            unreadable: None,
            result: ExampleResult::NotVerified,
            strict: false,
            p3: false,
            output_context: false,
            shell_next_fence: false,
            fence_location: None,
            from_output_region: false,
            unowned_lines: Vec::new(),
            owned_lines: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ResolvedReadme {
    pub(super) examples: Vec<ResolvedExample>,
    headings: Vec<String>,
    fence_lines: Vec<String>,
}

const DEFAULT_UNREADABLE_REASON: &str = "put the run command in its own fenced block with `$ `";

pub(super) fn resolved_location(source: &str, line: usize) -> String {
    format!("{source}:{line}")
}

fn is_shell_fence_name(info: Option<&str>) -> bool {
    let Some(info) = info else {
        return false;
    };
    let first = info
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(first.as_str(), "bash" | "sh" | "shell" | "zsh" | "console")
}

fn fence_has_non_shell_info(info: Option<&str>) -> bool {
    info.is_some_and(|value| !value.trim().is_empty()) && !is_shell_fence_name(info)
}

#[derive(Debug, Clone)]
struct ScanToken {
    text: String,
    command_position: bool,
}

fn scan_line_tokens(line: &str) -> Vec<ScanToken> {
    let clean = split_resolved_comment(line).0;
    let mut clean = clean.trim();
    if let Some(rest) = clean.strip_prefix("$ ") {
        clean = rest.trim();
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut command_position = true;
    let mut chars = clean.chars().peekable();
    let flush = |current: &mut String, command_position: &mut bool, tokens: &mut Vec<ScanToken>| {
        if !current.is_empty() {
            tokens.push(ScanToken {
                text: std::mem::take(current),
                command_position: *command_position,
            });
            *command_position = false;
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' => {
                // Split inside quotes with the same separators as outside.
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() => flush(&mut current, &mut command_position, &mut tokens),
            '$' => {
                if chars.peek() == Some(&'(') {
                    flush(&mut current, &mut command_position, &mut tokens);
                    chars.next();
                    command_position = true;
                } else {
                    current.push('$');
                }
            }
            '(' | ')' | ';' | '&' | '|' | '<' | '>' | '`' => {
                flush(&mut current, &mut command_position, &mut tokens);
                command_position = true;
            }
            _ => current.push(ch),
        }
    }
    flush(&mut current, &mut command_position, &mut tokens);
    tokens
}

#[derive(Debug, Clone)]
struct LineFacts {
    tokens: Vec<ScanToken>,
    touches_entry: bool,
    touches_module: bool,
    touches_plain_name: bool,
    starts_plain_name: bool,
    name_path_argument: bool,
    path_name_command: bool,
}

fn raw_token_is_path_like(token: &str) -> bool {
    let raw = token.replace('\\', "/");
    raw.contains('/') || raw.to_ascii_lowercase().ends_with(".exe")
}

fn line_facts(line: &str, location: &ProgramLocation, console_scripts: &[String]) -> LineFacts {
    let tokens = scan_line_tokens(line);
    let entry = location.entrypoint.trim_start_matches("./");
    let package = location.package.as_str();
    let mut facts = LineFacts {
        tokens: tokens.clone(),
        touches_entry: false,
        touches_module: false,
        touches_plain_name: false,
        starts_plain_name: false,
        name_path_argument: false,
        path_name_command: false,
    };
    for (index, token) in tokens.iter().enumerate() {
        let normalized = normalized_invocation_token(&token.text);
        let path_like = raw_token_is_path_like(&token.text);
        let entry_match = token_matches_entry(&token.text, entry);
        let module_token = normalized.strip_prefix("-m").unwrap_or(&normalized);
        let module_match = launch_form::module_matches(location, module_token);
        let plain_name = !path_like
            && (normalized == package
                || console_scripts.iter().any(|script| script == &normalized));
        if entry_match {
            facts.touches_entry = true;
        }
        if module_match {
            facts.touches_module = true;
        }
        if plain_name {
            facts.touches_plain_name = true;
        }
        if path_like {
            let basename = token_basename(&token.text);
            let name_match =
                basename == package || console_scripts.iter().any(|script| script == &basename);
            if name_match {
                if token.command_position {
                    facts.path_name_command = true;
                } else {
                    facts.name_path_argument = true;
                }
            }
        }
        if index == 0
            && (plain_name
                || (path_like && {
                    let basename = token_basename(&token.text);
                    basename == package || console_scripts.iter().any(|script| script == &basename)
                }))
        {
            facts.starts_plain_name = true;
        }
    }
    facts
}

fn normalize_unreadable_reason(reason: String) -> String {
    if matches!(
        reason.as_str(),
        "unsupported CLI invocation form" | "other file"
    ) {
        DEFAULT_UNREADABLE_REASON.to_string()
    } else {
        reason
    }
}

fn classify_line(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    source_label: &str,
    line_no: usize,
    raw_line: &str,
    fence_info: Option<&str>,
) -> LineKind {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
        return LineKind::Other;
    }
    let facts = line_facts(trimmed, location, console_scripts);
    let dollar_line = trimmed.starts_with("$ ");
    if !dollar_line && facts.tokens.len() == 1 && fence_has_non_shell_info(fence_info) {
        return LineKind::Other;
    }
    let touches_invocation = facts.touches_entry
        || facts.touches_module
        || facts.touches_plain_name
        || facts.path_name_command;
    if !touches_invocation {
        if facts.name_path_argument {
            return LineKind::NamePathArgument;
        }
        return LineKind::Other;
    }
    match parse_resolved_command(
        root,
        location,
        console_scripts,
        source_label,
        line_no,
        raw_line,
    ) {
        Ok(_) => LineKind::ReadInvocation,
        Err(reason) => LineKind::UnreadableInvocation(normalize_unreadable_reason(reason)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnderOtherKind {
    NotVerified,
    P3,
    Other,
}

fn classify_under_other_line(
    line: &str,
    location: &ProgramLocation,
    console_scripts: &[String],
) -> UnderOtherKind {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
        return UnderOtherKind::Other;
    }
    let facts = line_facts(trimmed, location, console_scripts);
    if (facts.tokens.len() >= 2 && (facts.touches_entry || facts.touches_module))
        || facts.starts_plain_name
    {
        return UnderOtherKind::NotVerified;
    }
    if facts.touches_entry
        || facts.touches_module
        || facts.touches_plain_name
        || facts.name_path_argument
        || facts.path_name_command
    {
        return UnderOtherKind::P3;
    }
    UnderOtherKind::Other
}

#[derive(Debug, Clone)]
struct RTok {
    text: String,
    quoted: bool,
    op: Option<char>,
}

fn split_resolved_comment(line: &str) -> (String, Option<String>) {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = line[i..].chars().next().unwrap();
        let next = i + ch.len_utf8();
        if let Some(q) = quote {
            if q == '"' && escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            i = next;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '#' if i == 0
                || line[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace) =>
            {
                let comment = line[next..].trim().to_string();
                return (line[..i].trim_end().to_string(), Some(comment));
            }
            _ => {}
        }
        i = next;
    }
    (line.to_string(), None)
}

fn lex_resolved_line(line: &str) -> Result<Vec<RTok>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quoted_any = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = line.chars().peekable();
    let flush = |cur: &mut String, quoted_any: &mut bool, tokens: &mut Vec<RTok>| {
        if !cur.is_empty() || *quoted_any {
            tokens.push(RTok {
                text: std::mem::take(cur),
                quoted: *quoted_any,
                op: None,
            });
        }
        *quoted_any = false;
    };
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if q == '"' && escaped {
                cur.push(ch);
                escaped = false;
                continue;
            }
            if q == '"' && ch == '\\' {
                match chars.peek().copied() {
                    Some('"') | Some('\\') => {
                        cur.push(chars.next().unwrap());
                    }
                    Some('$') | Some('`') => return Err("shell expansion".to_string()),
                    Some(other) => {
                        cur.push('\\');
                        cur.push(other);
                        chars.next();
                    }
                    None => cur.push('\\'),
                }
                continue;
            }
            if ch == q {
                quote = None;
                continue;
            }
            if q == '"' && matches!(ch, '$' | '`') {
                return Err("shell expansion".to_string());
            }
            cur.push(ch);
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                quoted_any = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                } else {
                    return Err("dangling escape".to_string());
                }
            }
            c if c.is_whitespace() => flush(&mut cur, &mut quoted_any, &mut tokens),
            '|' | '<' | '>' | ';' | '&' => {
                if ch == '|' && chars.peek() == Some(&'|') {
                    return Err("shell operator".to_string());
                }
                if ch == '&' && chars.peek() == Some(&'&') {
                    return Err("shell operator".to_string());
                }
                if matches!(ch, '>' | ';' | '&') {
                    return Err(format!("shell operator {ch}"));
                }
                flush(&mut cur, &mut quoted_any, &mut tokens);
                tokens.push(RTok {
                    text: ch.to_string(),
                    quoted: false,
                    op: Some(ch),
                });
            }
            '`' | '$' | '*' | '?' => return Err("shell expansion/glob".to_string()),
            _ => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".to_string());
    }
    flush(&mut cur, &mut quoted_any, &mut tokens);
    Ok(tokens)
}

fn decode_cli_escapes(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(next) = chars.next() else {
            out.push('\\');
            break;
        };
        match next {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '\\' => out.push('\\'),
            '0' => out.push('\0'),
            'x' => {
                let mut hex = String::new();
                for _ in 0..2 {
                    if let Some(c) = chars.peek().copied()
                        && c.is_ascii_hexdigit()
                    {
                        hex.push(c);
                        chars.next();
                    }
                }
                if hex.len() == 2
                    && let Ok(value) = u8::from_str_radix(&hex, 16)
                {
                    out.push(value as char);
                    continue;
                }
                out.push_str("\\x");
                out.push_str(&hex);
            }
            other => out.push(other),
        }
    }
    out
}

fn read_example_input(
    root: &Path,
    file: &str,
    kind: &str,
    outside: &str,
    remaining: &mut u64,
) -> Result<String, String> {
    let path = Path::new(file);
    if path.is_absolute() || file.split('/').any(|part| part == "..") {
        return Err(outside.to_string());
    }
    let resolved = crate::tools::path_guard::resolve_existing(root, file)
        .map_err(|_| format!("{kind} file missing: {file}"))?;
    let metadata = std::fs::metadata(&resolved)
        .map_err(|error| format!("{kind} file unreadable: {file}: {error}"))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{kind} file is not a regular file: {file}"));
    }
    let limit = *remaining;
    if metadata.len() > limit {
        return Err(format!(
            "{kind} input exceeds {MAX_EXAMPLE_STDIN_INPUT_BYTES} bytes: {file}"
        ));
    }
    let bytes = crate::planner::artifact_contract_checks::read_regular_bounded(&resolved, limit)
        .map_err(|error| {
            if matches!(
                error,
                crate::planner::artifact_contract_checks::SafeReadError::TooLarge(_)
            ) {
                format!("{kind} input exceeds {MAX_EXAMPLE_STDIN_INPUT_BYTES} bytes: {file}")
            } else {
                format!("{kind} file unreadable: {file}: {error}")
            }
        })?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "{kind} input exceeds {MAX_EXAMPLE_STDIN_INPUT_BYTES} bytes: {file}"
        ));
    }
    *remaining = limit - bytes.len() as u64;
    String::from_utf8(bytes).map_err(|_| format!("{kind} file is not valid UTF-8: {file}"))
}

fn resolved_pipe_stdin(root: &Path, words: &[String]) -> Result<String, String> {
    let Some(first) = words.first() else {
        return Err("empty pipe source".to_string());
    };
    if first == "cat" {
        let files = &words[1..];
        if files.is_empty() {
            return Err("cat without file".to_string());
        }
        let mut remaining = MAX_EXAMPLE_STDIN_INPUT_BYTES;
        let mut out = String::new();
        for file in files {
            out.push_str(&read_example_input(
                root,
                file,
                "pipe",
                "pipe file outside workspace",
                &mut remaining,
            )?);
        }
        return Ok(out);
    }
    if first == "printf" {
        let Some(format) = words.get(1) else {
            return Err("printf without format".to_string());
        };
        let mut args = words[2..].iter();
        let mut out = String::new();
        let mut chars = format.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                Some('s') => {
                    chars.next();
                    out.push_str(args.next().map(String::as_str).unwrap_or(""));
                }
                Some(_) | None => return Err("unsupported printf format".to_string()),
            }
        }
        return Ok(decode_cli_escapes(&out));
    }
    if first == "echo" {
        let mut newline = true;
        let mut escapes = false;
        let mut index = 1;
        while let Some(flag) = words.get(index) {
            if !matches!(flag.as_str(), "-n" | "-e" | "-ne" | "-en") {
                break;
            }
            if flag.contains('n') {
                newline = false;
            }
            if flag.contains('e') {
                escapes = true;
            }
            index += 1;
        }
        let mut text = words[index..].join(" ");
        if escapes {
            text = decode_cli_escapes(&text);
        }
        if newline {
            text.push('\n');
        }
        return Ok(text);
    }
    Err("unsupported pipe source".to_string())
}

fn resolved_placeholder_value(root: &Path, name: &str) -> Option<String> {
    let data = root.join("data");
    let mut samples = std::fs::read_dir(data)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            entry
                .path()
                .strip_prefix(root)
                .ok()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        })
        .collect::<Vec<_>>();
    samples.sort();
    if samples.is_empty() {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("column") || lower.contains("csv") {
        let sample = samples
            .iter()
            .find(|sample| sample.ends_with(".csv"))
            .unwrap_or(&samples[0]);
        let text = std::fs::read_to_string(root.join(sample)).ok()?;
        let header = text.lines().next()?;
        return header
            .split(',')
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(str::to_string);
    }
    if ["pattern", "search", "query", "string"]
        .iter()
        .any(|token| lower.contains(token))
    {
        let sample = samples
            .iter()
            .find(|sample| sample.ends_with(".txt"))
            .unwrap_or(&samples[0]);
        let text = std::fs::read_to_string(root.join(sample)).ok()?;
        let value = text
            .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '-')))
            .find(|value| !value.is_empty())?;
        return Some(value.to_string());
    }
    Some(samples[0].clone())
}

fn normalize_resolved_args(root: &Path, tokens: &[RTok]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut optional = false;
    for token in tokens {
        if token.quoted {
            out.push(token.text.clone());
            continue;
        }
        let word = token.text.as_str();
        let opens = word.matches('[').count();
        let closes = word.matches(']').count();
        if optional || opens > 0 {
            if opens > 1 || closes > 1 || (optional && opens > 0) {
                return Err("ambiguous optional notation".to_string());
            }
            optional = closes == 0;
            continue;
        }
        if closes > 0 {
            return Err("unmatched optional notation".to_string());
        }
        if word.starts_with('<') && word.ends_with('>') && word.len() > 2 {
            let value = resolved_placeholder_value(root, &word[1..word.len() - 1])
                .ok_or_else(|| format!("unresolved placeholder {word}"))?;
            out.push(value);
            continue;
        }
        if word.contains(['<', '>', '[', ']']) {
            return Err(format!("unsupported notation {word}"));
        }
        out.push(word.to_string());
    }
    if optional {
        return Err("unterminated optional group".to_string());
    }
    Ok(out)
}

fn normalized_invocation_token(token: &str) -> String {
    token
        .trim_matches(['\'', '"'])
        .trim_start_matches("./")
        .replace('\\', "/")
}

fn token_matches_entry(token: &str, entry: &str) -> bool {
    let token = normalized_invocation_token(token);
    token == entry || token.ends_with(&format!("/{entry}"))
}

fn token_basename(token: &str) -> String {
    let token = normalized_invocation_token(token);
    let basename = token.rsplit('/').next().unwrap_or(&token);
    basename
        .strip_suffix(".exe")
        .unwrap_or(basename)
        .to_string()
}

fn parse_resolved_command(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    source_label: &str,
    line_no: usize,
    raw_line: &str,
) -> Result<(ResolvedExample, Option<String>), String> {
    let trimmed = raw_line.trim();
    let code = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
    let (code, inline_comment) = split_resolved_comment(code);
    let tokens = lex_resolved_line(&code)?;
    let mut pipe_at = None;
    let mut redir_at = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.op == Some('|') {
            if pipe_at.is_some() {
                return Err("unsupported pipeline".to_string());
            }
            pipe_at = Some(index);
        } else if token.op == Some('<') {
            if redir_at.is_some() {
                return Err("multiple redirections".to_string());
            }
            redir_at = Some(index);
        }
    }
    if pipe_at.is_some() && redir_at.is_some() {
        return Err("unsupported pipeline with redirection".to_string());
    }
    let mut stdin_text = None;
    let mut command_tokens = tokens.clone();
    if let Some(index) = redir_at {
        if index + 1 >= command_tokens.len() {
            return Err("redirection missing file".to_string());
        }
        let file = command_tokens[index + 1].text.clone();
        command_tokens.drain(index..index + 2);
        let mut remaining = MAX_EXAMPLE_STDIN_INPUT_BYTES;
        stdin_text = Some(read_example_input(
            root,
            &file,
            "redirection",
            "redirection outside workspace",
            &mut remaining,
        )?);
    }
    if let Some(index) = pipe_at {
        let left = tokens[..index]
            .iter()
            .map(|token| token.text.clone())
            .collect::<Vec<_>>();
        stdin_text = Some(resolved_pipe_stdin(root, &left)?);
        command_tokens = tokens[index + 1..].to_vec();
    }
    if command_tokens.iter().any(|token| token.op.is_some()) {
        return Err("unsupported shell control operator".to_string());
    }
    let mut index = 0usize;
    let mut env_prefix = false;
    while index < command_tokens.len() {
        let text = &command_tokens[index].text;
        let quoted = command_tokens[index].quoted;
        if quoted || !text.contains('=') {
            break;
        }
        let Some((name, value)) = text.split_once('=') else {
            break;
        };
        if !name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            break;
        }
        if name != "PYTHONPATH" || !matches!(value, "src" | "./src") {
            return Err(format!("unsupported env {name}"));
        }
        env_prefix = true;
        index += 1;
    }
    let command_start = index;
    let classify_line = command_tokens[command_start..]
        .iter()
        .map(|token| token.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let mut form = launch_form::classify_line(&classify_line, location, console_scripts)
        .ok_or_else(|| "unsupported CLI invocation form".to_string())?;
    if env_prefix {
        form = match form {
            LaunchForm::DirectPath => LaunchForm::EnvDirectPath,
            LaunchForm::Module => LaunchForm::EnvModule,
            other => other,
        };
    }
    let mut console_script = None;
    let mut index = command_start;
    if form == LaunchForm::ConsoleScript {
        let script = command_tokens
            .get(index)
            .map(|token| token.text.clone())
            .ok_or_else(|| "console script missing".to_string())?;
        if !console_scripts.iter().any(|name| name == &script) {
            return Err("unknown console script".to_string());
        }
        console_script = Some(script);
        index += 1;
    } else if matches!(form, LaunchForm::Module | LaunchForm::EnvModule) {
        index += 1;
        let mut attached_module = false;
        while index < command_tokens.len() && command_tokens[index].text.starts_with('-') {
            let flag = command_tokens[index].text.clone();
            index += 1;
            if flag == "-m" {
                break;
            }
            if launch_form::attached_module_option(&flag).is_some() {
                attached_module = true;
                break;
            }
            if flag.starts_with("-c") {
                return Err("python -c".to_string());
            }
        }
        if !attached_module {
            if index >= command_tokens.len() {
                return Err("module missing".to_string());
            }
            index += 1;
        }
    } else {
        index += 1;
        while index < command_tokens.len() && command_tokens[index].text.starts_with('-') {
            let flag = command_tokens[index].text.clone();
            if flag.starts_with("-c") {
                return Err("python -c".to_string());
            }
            if !matches!(flag.as_str(), "-B" | "-u" | "-O") {
                return Err(format!("unsupported python flag {flag}"));
            }
            index += 1;
        }
        if index >= command_tokens.len() {
            return Err("program path missing".to_string());
        }
        let target = command_tokens[index]
            .text
            .trim_matches(['\'', '"'])
            .trim_start_matches("./")
            .replace('\\', "/");
        if target != location.entrypoint {
            return Err("other file".to_string());
        }
        index += 1;
    }
    let args = normalize_resolved_args(root, &command_tokens[index..])?;
    let invocation = Invocation {
        entry: PathBuf::from(&location.entrypoint),
        launch_form: form,
        console_script,
    };
    let mut example = ResolvedExample::new(source_label, line_no, raw_line.trim().to_string());
    example.invocation = Some(invocation);
    example.args = args;
    example.stdin = stdin_text;
    Ok((example, inline_comment))
}

struct LogicalResolvedLines {
    lines: Vec<(usize, String)>,
    line_spans: HashMap<usize, Vec<usize>>,
}

fn logical_resolved_lines(body: &[(usize, String)]) -> LogicalResolvedLines {
    let mut out = Vec::new();
    let mut spans = HashMap::new();
    let mut index = 0usize;
    while index < body.len() {
        let line_no = body[index].0;
        let mut physical = vec![line_no];
        let mut merged = body[index].1.clone();
        while !merged.trim_start().starts_with('#') && merged.trim_end().ends_with('\\') {
            let trimmed = merged.trim_end();
            merged = trimmed[..trimmed.len() - 1].to_string();
            index += 1;
            if index >= body.len() {
                break;
            }
            physical.push(body[index].0);
            merged.push_str(&body[index].1);
        }
        spans.insert(line_no, physical);
        out.push((line_no, merged));
        index += 1;
    }
    LogicalResolvedLines {
        lines: out,
        line_spans: spans,
    }
}

struct ResolvedBlock {
    body: Vec<(usize, String)>,
    fenced: bool,
    info: Option<String>,
    opening_line: usize,
    labeled_before: bool,
}

struct ResolvedReader<'a> {
    root: &'a Path,
    location: &'a ProgramLocation,
    console_scripts: &'a [String],
    source_label: &'a str,
}

fn extract_resolved_blocks(raw: &[&str]) -> Vec<ResolvedBlock> {
    let mut blocks = Vec::new();
    let mut index = 0usize;
    let mut label_pending = false;
    while index < raw.len() {
        let trimmed = raw[index].trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = if trimmed.starts_with("```") { '`' } else { '~' };
            let run = trimmed.chars().take_while(|ch| *ch == marker).count();
            let mut end = index + 1;
            while end < raw.len() {
                let candidate = raw[end].trim();
                if candidate.starts_with(marker)
                    && candidate.chars().take_while(|ch| *ch == marker).count() >= run
                    && candidate.chars().all(|ch| ch == marker)
                {
                    break;
                }
                end += 1;
            }
            let closed = end < raw.len();
            let content_end = if closed { end } else { raw.len() };
            let opening_indent = raw[index]
                .chars()
                .take_while(|ch| ch.is_whitespace())
                .collect::<String>();
            let body = raw[index + 1..content_end]
                .iter()
                .enumerate()
                .map(|(offset, line)| {
                    (
                        index + 2 + offset,
                        line.strip_prefix(&opening_indent)
                            .unwrap_or(line)
                            .to_string(),
                    )
                })
                .collect::<Vec<_>>();
            let info = trimmed[run..].trim().to_string();
            blocks.push(ResolvedBlock {
                body,
                fenced: true,
                info: Some(info),
                opening_line: index + 1,
                labeled_before: label_pending,
            });
            label_pending = false;
            index = if closed { end + 1 } else { raw.len() };
            continue;
        }
        if trimmed.is_empty() {
            index += 1;
            continue;
        }
        if is_output_label(trimmed) {
            label_pending = true;
            index += 1;
            continue;
        }
        if trimmed.starts_with("$ ") {
            let mut body = vec![(index + 1, raw[index].to_string())];
            let mut next = index + 1;
            while next < raw.len() {
                let candidate = raw[next].trim();
                if candidate.is_empty()
                    || candidate.starts_with("```")
                    || candidate.starts_with("~~~")
                    || candidate.starts_with("$ ")
                    || is_output_label(candidate)
                {
                    break;
                }
                body.push((next + 1, raw[next].to_string()));
                next += 1;
            }
            blocks.push(ResolvedBlock {
                body,
                fenced: false,
                info: None,
                opening_line: index + 1,
                labeled_before: label_pending,
            });
            label_pending = false;
            index = next;
            continue;
        }
        label_pending = false;
        index += 1;
    }
    blocks
}

fn next_line_is_read_command(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    source_label: &str,
    lines: &[(usize, String)],
    pos: usize,
    fence_info: Option<&str>,
) -> bool {
    let Some((line_no, line)) = lines.get(pos + 1) else {
        return false;
    };
    if *line_no != lines[pos].0 + 1 {
        return false;
    }
    matches!(
        classify_line(
            root,
            location,
            console_scripts,
            source_label,
            *line_no,
            line,
            fence_info
        ),
        LineKind::ReadInvocation
    )
}

fn add_example_comment(example: &mut ResolvedExample, line_no: usize, trimmed: &str) {
    let body = trimmed
        .strip_prefix("# ")
        .unwrap_or_else(|| trimmed.strip_prefix('#').unwrap_or(trimmed))
        .trim()
        .to_string();
    example.comments.push(ResolvedComment {
        line: line_no,
        body,
    });
    if example.unreadable.is_some() {
        example.output_context = true;
    }
}

fn attach_block_output(
    example: &mut ResolvedExample,
    lines: &[(usize, String)],
    strict: bool,
    fence_location: Option<String>,
    shell_next_fence: bool,
    line_spans: &HashMap<usize, Vec<usize>>,
) -> bool {
    let mut attached = false;
    for (line_no, line) in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            add_example_comment(example, *line_no, trimmed);
            record_owned_logical(example, *line_no, line_spans);
            attached = true;
            continue;
        }
        if is_output_label(trimmed) {
            example.strict = true;
            record_owned_logical(example, *line_no, line_spans);
            continue;
        }
        example.expected.push(line.trim_end().to_string());
        record_owned_logical(example, *line_no, line_spans);
        attached = true;
    }
    if strict {
        example.strict = true;
    }
    if shell_next_fence {
        example.shell_next_fence = true;
        if let Some(location) = fence_location {
            example.fence_location = Some(location);
        }
    }
    attached
}

fn push_unreadable_example(
    out: &mut ResolvedReadme,
    source_label: &str,
    line_no: usize,
    raw_line: &str,
    reason: String,
    line_without_prompt: &str,
    output_context: bool,
) -> usize {
    let mut example = ResolvedExample::new(source_label, line_no, raw_line.trim().to_string());
    example.unreadable = Some(reason);
    example.output_context = output_context;
    let (_, inline_comment) = split_resolved_comment(line_without_prompt);
    if let Some(comment) = inline_comment {
        example.comments.push(ResolvedComment {
            line: line_no,
            body: comment,
        });
        example.output_context = true;
    }
    let index = out.examples.len();
    out.examples.push(example);
    index
}

fn push_p3_example(
    out: &mut ResolvedReadme,
    source_label: &str,
    line_no: usize,
    line: &str,
) -> usize {
    let mut example = ResolvedExample::new(source_label, line_no, line.trim().to_string());
    example.p3 = true;
    example.unreadable =
        Some("unverified line: project path appears as an argument of another command".to_string());
    let index = out.examples.len();
    out.examples.push(example);
    index
}

fn push_under_other_not_verified_example(
    out: &mut ResolvedReadme,
    source_label: &str,
    line_no: usize,
    line: &str,
) -> usize {
    let mut example = ResolvedExample::new(source_label, line_no, line.trim().to_string());
    example.unreadable = Some("unverified line: invocation under another command".to_string());
    example.output_context = true;
    let index = out.examples.len();
    out.examples.push(example);
    index
}

enum Owner {
    None,
    Read(usize),
    Unreadable(usize),
    Unowned(usize),
    Other,
}

fn pending_from_last(out: &ResolvedReadme, last_new: Option<usize>) -> Option<usize> {
    last_new.and_then(|idx| {
        let example = out.examples.get(idx)?;
        (!example.p3
            && (example.invocation.is_some() || example.unreadable.is_some())
            && example.expected.is_empty()
            && example.comments.is_empty()
            && !example.output_context
            && example.unowned_lines.is_empty())
        .then_some(idx)
    })
}

fn add_unowned_line(example: &mut ResolvedExample, source_label: &str, line_no: usize) {
    let location = resolved_location(source_label, line_no);
    if !example.unowned_lines.contains(&location) {
        example.unowned_lines.push(location);
    }
}

fn mark_example_unowned(
    out: &mut ResolvedReadme,
    idx: usize,
    source_label: &str,
    lines: &[(usize, String)],
) {
    if let Some(example) = out.examples.get_mut(idx) {
        for (line_no, _) in lines {
            add_unowned_line(example, source_label, *line_no);
        }
    }
}

fn record_owned_line(example: &mut ResolvedExample, line_no: usize) {
    let location = resolved_location(&example.source, line_no);
    if !example.owned_lines.contains(&location) {
        example.owned_lines.push(location);
    }
}

fn record_owned_logical(
    example: &mut ResolvedExample,
    line_no: usize,
    line_spans: &HashMap<usize, Vec<usize>>,
) {
    if let Some(physical) = line_spans.get(&line_no) {
        for line in physical {
            record_owned_line(example, *line);
        }
    } else {
        record_owned_line(example, line_no);
    }
}

pub(super) fn unverified_readme_lines_for(
    readme: &ResolvedReadme,
    verified_examples: &[usize],
) -> Vec<String> {
    let mut verified = BTreeSet::new();
    for index in verified_examples {
        if let Some(example) = readme.examples.get(*index) {
            verified.extend(example.owned_lines.iter().cloned());
        }
    }
    let mut lines = readme
        .fence_lines
        .iter()
        .filter(|line| !verified.contains(*line))
        .cloned()
        .collect::<Vec<_>>();
    lines.sort_by(|left, right| {
        let (left_source, left_line) = split_location(left);
        let (right_source, right_line) = split_location(right);
        (left_source, left_line, left.as_str()).cmp(&(right_source, right_line, right.as_str()))
    });
    lines.dedup();
    lines
}

fn split_location(value: &str) -> (&str, Option<usize>) {
    let Some((source, line)) = value.rsplit_once(':') else {
        return (value, None);
    };
    let Ok(number) = line.parse::<usize>() else {
        return (value, None);
    };
    (source, Some(number))
}

fn dollar_line_is_unowned_content(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("$ ") else {
        return false;
    };
    let clean = split_resolved_comment(rest.trim()).0;
    let first = clean.split_whitespace().next().unwrap_or_default();
    if first.is_empty() {
        return true;
    }
    !first.chars().any(|ch| ch.is_ascii_alphabetic())
}

struct LeadingScan {
    found_command: bool,
    has_unowned_dollar: bool,
    lines: Vec<(usize, String)>,
}

fn scan_leading_unowned(
    reader: &ResolvedReader<'_>,
    lines: &[(usize, String)],
    fence_info: Option<&str>,
) -> LeadingScan {
    let mut scan = LeadingScan {
        found_command: false,
        has_unowned_dollar: false,
        lines: Vec::new(),
    };
    for (line_no, line) in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
            continue;
        }
        if trimmed.starts_with("$ ") {
            if dollar_line_is_unowned_content(trimmed) {
                scan.has_unowned_dollar = true;
                scan.lines.push((*line_no, line.clone()));
                continue;
            }
            scan.found_command = true;
            break;
        }
        match classify_line(
            reader.root,
            reader.location,
            reader.console_scripts,
            reader.source_label,
            *line_no,
            line,
            fence_info,
        ) {
            LineKind::ReadInvocation | LineKind::UnreadableInvocation(_) => {
                scan.found_command = true;
                break;
            }
            _ => scan.lines.push((*line_no, line.clone())),
        }
    }
    scan
}

fn last_active_example(out: &ResolvedReadme, from: usize) -> Option<usize> {
    (from..out.examples.len()).rev().find(|&idx| {
        let example = &out.examples[idx];
        !example.p3 && (example.invocation.is_some() || example.unreadable.is_some())
    })
}

fn process_dollar_block(
    reader: &ResolvedReader<'_>,
    block: &ResolvedBlock,
    lines: &[(usize, String)],
    line_spans: &HashMap<usize, Vec<usize>>,
    out: &mut ResolvedReadme,
    previous_example: Option<usize>,
) -> Option<usize> {
    let root = reader.root;
    let location = reader.location;
    let console_scripts = reader.console_scripts;
    let source_label = reader.source_label;
    let mut owner = Owner::None;
    let mut last_new = None;
    let mut last_was_blank = true;
    for (pos, (line_no, line)) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            last_was_blank = true;
            continue;
        }
        if trimmed.starts_with("$ ") && dollar_line_is_unowned_content(trimmed) {
            let target = match owner {
                Owner::Read(idx) | Owner::Unreadable(idx) | Owner::Unowned(idx) => Some(idx),
                Owner::None | Owner::Other => previous_example,
            };
            if let Some(idx) = target {
                if let Some(example) = out.examples.get_mut(idx) {
                    add_unowned_line(example, source_label, *line_no);
                }
                owner = Owner::Unowned(idx);
            } else {
                owner = Owner::Other;
            }
            last_was_blank = false;
            continue;
        }
        if trimmed.starts_with("$ ") {
            let kind = classify_line(
                root,
                location,
                console_scripts,
                source_label,
                *line_no,
                line,
                block.info.as_deref(),
            );
            match kind {
                LineKind::ReadInvocation => {
                    if let Ok((mut example, inline_comment)) = parse_resolved_command(
                        root,
                        location,
                        console_scripts,
                        source_label,
                        *line_no,
                        line,
                    ) {
                        if let Some(comment) = inline_comment {
                            example.comments.push(ResolvedComment {
                                line: *line_no,
                                body: comment,
                            });
                        }
                        record_owned_logical(&mut example, *line_no, line_spans);
                        let idx = out.examples.len();
                        out.examples.push(example);
                        owner = Owner::Read(idx);
                        last_new = Some(idx);
                    } else {
                        owner = Owner::Other;
                    }
                }
                LineKind::UnreadableInvocation(reason) => {
                    let code = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
                    let idx = push_unreadable_example(
                        out,
                        source_label,
                        *line_no,
                        line,
                        reason,
                        code,
                        false,
                    );
                    if let Some(example) = out.examples.get_mut(idx) {
                        record_owned_logical(example, *line_no, line_spans);
                    }
                    owner = Owner::Unreadable(idx);
                    last_new = Some(idx);
                }
                LineKind::NamePathArgument => {
                    let idx = push_p3_example(out, source_label, *line_no, line);
                    if let Some(example) = out.examples.get_mut(idx) {
                        record_owned_logical(example, *line_no, line_spans);
                    }
                    owner = Owner::Other;
                }
                LineKind::Other => {
                    owner = Owner::Other;
                }
            }
            last_was_blank = false;
            continue;
        }
        match owner {
            Owner::Read(idx) | Owner::Unreadable(idx) => {
                if trimmed.starts_with('#') {
                    if last_was_blank
                        && block.fenced
                        && next_line_is_read_command(
                            root,
                            location,
                            console_scripts,
                            source_label,
                            lines,
                            pos,
                            block.info.as_deref(),
                        )
                    {
                        out.headings.push(resolved_location(source_label, *line_no));
                    } else if let Some(example) = out.examples.get_mut(idx) {
                        add_example_comment(example, *line_no, trimmed);
                        record_owned_logical(example, *line_no, line_spans);
                    }
                    last_was_blank = false;
                    continue;
                }
                if is_output_label(trimmed) {
                    if let Some(example) = out.examples.get_mut(idx) {
                        example.strict = true;
                        record_owned_logical(example, *line_no, line_spans);
                    }
                    last_was_blank = false;
                    continue;
                }
                if let Some(example) = out.examples.get_mut(idx) {
                    example.expected.push(line.trim_end().to_string());
                    record_owned_logical(example, *line_no, line_spans);
                    if matches!(owner, Owner::Read(_)) {
                        example.strict = true;
                    }
                }
                last_was_blank = false;
            }
            Owner::Unowned(idx) => {
                if !trimmed.starts_with('#')
                    && !is_output_label(trimmed)
                    && let Some(example) = out.examples.get_mut(idx)
                {
                    add_unowned_line(example, source_label, *line_no);
                }
                last_was_blank = false;
            }
            Owner::Other => {
                if trimmed.starts_with('#') || is_output_label(trimmed) {
                    last_was_blank = false;
                    continue;
                }
                let kind = classify_under_other_line(trimmed, location, console_scripts);
                match kind {
                    UnderOtherKind::NotVerified => {
                        let idx = push_under_other_not_verified_example(
                            out,
                            source_label,
                            *line_no,
                            line,
                        );
                        if let Some(example) = out.examples.get_mut(idx) {
                            record_owned_logical(example, *line_no, line_spans);
                        }
                    }
                    UnderOtherKind::P3 => {
                        let idx = push_p3_example(out, source_label, *line_no, line);
                        if let Some(example) = out.examples.get_mut(idx) {
                            record_owned_logical(example, *line_no, line_spans);
                        }
                    }
                    UnderOtherKind::Other => {}
                }
                last_was_blank = false;
            }
            Owner::None => {
                if trimmed.starts_with('#') || is_output_label(trimmed) {
                    last_was_blank = false;
                    continue;
                }
                let kind = classify_line(
                    root,
                    location,
                    console_scripts,
                    source_label,
                    *line_no,
                    line,
                    block.info.as_deref(),
                );
                match kind {
                    LineKind::ReadInvocation => {
                        if let Ok((mut example, inline_comment)) = parse_resolved_command(
                            root,
                            location,
                            console_scripts,
                            source_label,
                            *line_no,
                            line,
                        ) {
                            if let Some(comment) = inline_comment {
                                example.comments.push(ResolvedComment {
                                    line: *line_no,
                                    body: comment,
                                });
                            }
                            record_owned_logical(&mut example, *line_no, line_spans);
                            let idx = out.examples.len();
                            out.examples.push(example);
                            owner = Owner::Read(idx);
                            last_new = Some(idx);
                        } else {
                            owner = Owner::Other;
                        }
                    }
                    LineKind::UnreadableInvocation(reason) => {
                        let code = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim();
                        let idx = push_unreadable_example(
                            out,
                            source_label,
                            *line_no,
                            line,
                            reason,
                            code,
                            false,
                        );
                        if let Some(example) = out.examples.get_mut(idx) {
                            record_owned_logical(example, *line_no, line_spans);
                        }
                        owner = Owner::Unreadable(idx);
                        last_new = Some(idx);
                    }
                    LineKind::NamePathArgument => {
                        let idx = push_p3_example(out, source_label, *line_no, line);
                        if let Some(example) = out.examples.get_mut(idx) {
                            record_owned_logical(example, *line_no, line_spans);
                        }
                        owner = Owner::Other;
                    }
                    LineKind::Other => {
                        owner = Owner::Other;
                    }
                }
                last_was_blank = false;
            }
        }
    }
    pending_from_last(out, last_new)
}

fn process_no_dollar_block(
    reader: &ResolvedReader<'_>,
    block: &ResolvedBlock,
    lines: &[(usize, String)],
    line_spans: &HashMap<usize, Vec<usize>>,
    out: &mut ResolvedReadme,
    from_next_shell_fence: bool,
) -> Option<usize> {
    let root = reader.root;
    let location = reader.location;
    let console_scripts = reader.console_scripts;
    let source_label = reader.source_label;
    let mut owner: Option<usize> = None;
    let mut last_new = None;
    let mut last_was_blank = true;
    for (pos, (line_no, line)) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            last_was_blank = true;
            continue;
        }
        if trimmed.starts_with('#') {
            if let Some(idx) = owner {
                if last_was_blank
                    && block.fenced
                    && next_line_is_read_command(
                        root,
                        location,
                        console_scripts,
                        source_label,
                        lines,
                        pos,
                        block.info.as_deref(),
                    )
                {
                    out.headings.push(resolved_location(source_label, *line_no));
                } else if let Some(example) = out.examples.get_mut(idx) {
                    add_example_comment(example, *line_no, trimmed);
                    record_owned_logical(example, *line_no, line_spans);
                }
            }
            last_was_blank = false;
            continue;
        }
        if is_output_label(trimmed) {
            if let Some(idx) = owner
                && let Some(example) = out.examples.get_mut(idx)
            {
                example.strict = true;
                record_owned_logical(example, *line_no, line_spans);
            }
            last_was_blank = false;
            continue;
        }
        let kind = classify_line(
            root,
            location,
            console_scripts,
            source_label,
            *line_no,
            line,
            block.info.as_deref(),
        );
        match kind {
            LineKind::ReadInvocation => {
                let facts = line_facts(trimmed, location, console_scripts);
                let from_output_region =
                    (owner.is_some() || from_next_shell_fence) && facts.starts_plain_name;
                match parse_resolved_command(
                    root,
                    location,
                    console_scripts,
                    source_label,
                    *line_no,
                    line,
                ) {
                    Ok((mut example, inline_comment)) => {
                        example.from_output_region = from_output_region;
                        if let Some(comment) = inline_comment {
                            example.comments.push(ResolvedComment {
                                line: *line_no,
                                body: comment,
                            });
                        }
                        record_owned_logical(&mut example, *line_no, line_spans);
                        let idx = out.examples.len();
                        out.examples.push(example);
                        owner = Some(idx);
                        last_new = Some(idx);
                    }
                    Err(reason) => {
                        let idx = push_unreadable_example(
                            out,
                            source_label,
                            *line_no,
                            line,
                            normalize_unreadable_reason(reason),
                            trimmed,
                            owner.is_some(),
                        );
                        if let Some(example) = out.examples.get_mut(idx) {
                            record_owned_logical(example, *line_no, line_spans);
                        }
                        owner = Some(idx);
                        last_new = Some(idx);
                    }
                }
                last_was_blank = false;
            }
            LineKind::UnreadableInvocation(reason) => {
                let output_context = owner.is_some();
                let idx = push_unreadable_example(
                    out,
                    source_label,
                    *line_no,
                    line,
                    reason,
                    trimmed,
                    output_context,
                );
                if let Some(example) = out.examples.get_mut(idx) {
                    record_owned_logical(example, *line_no, line_spans);
                }
                owner = Some(idx);
                last_new = Some(idx);
                last_was_blank = false;
            }
            LineKind::NamePathArgument => {
                if let Some(idx) = owner {
                    if let Some(example) = out.examples.get_mut(idx) {
                        example.expected.push(line.trim_end().to_string());
                        record_owned_logical(example, *line_no, line_spans);
                        if example.unreadable.is_some() {
                            example.output_context = true;
                        }
                    }
                } else {
                    let idx = push_p3_example(out, source_label, *line_no, line);
                    if let Some(example) = out.examples.get_mut(idx) {
                        record_owned_logical(example, *line_no, line_spans);
                    }
                }
                last_was_blank = false;
            }
            LineKind::Other => {
                if let Some(idx) = owner {
                    if let Some(example) = out.examples.get_mut(idx) {
                        example.expected.push(line.trim_end().to_string());
                        record_owned_logical(example, *line_no, line_spans);
                        if example.unreadable.is_some() {
                            example.output_context = true;
                        }
                    }
                } else {
                    // Other lines are dropped only in a standalone fence without
                    // any invocation (or under another command / outside fences).
                }
                last_was_blank = false;
            }
        }
    }
    pending_from_last(out, last_new)
}

pub(super) fn parse_resolved_text(
    root: &Path,
    location: &ProgramLocation,
    console_scripts: &[String],
    text: &str,
    source_label: &str,
) -> ResolvedReadme {
    let raw = text.lines().collect::<Vec<_>>();
    let blocks = extract_resolved_blocks(&raw);
    let reader = ResolvedReader {
        root,
        location,
        console_scripts,
        source_label,
    };
    let mut out = ResolvedReadme::default();
    let mut pending: Option<usize> = None;
    let mut previous_example: Option<usize> = None;
    for block in blocks {
        let LogicalResolvedLines { lines, line_spans } = logical_resolved_lines(&block.body);
        if block.fenced {
            for (line_no, line) in &block.body {
                if !line.trim().is_empty() {
                    out.fence_lines
                        .push(resolved_location(source_label, *line_no));
                }
            }
        }
        if block.labeled_before {
            let target = pending.or_else(|| {
                out.examples.iter().rposition(|example| {
                    example.invocation.is_some() || example.unreadable.is_some()
                })
            });
            if let Some(idx) = target {
                if let Some(example) = out.examples.get_mut(idx) {
                    attach_block_output(example, &lines, true, None, false, &line_spans);
                    previous_example = Some(idx);
                }
                pending = None;
                continue;
            }
        }
        let has_dollar = if block.fenced {
            lines
                .iter()
                .any(|(_, line)| line.trim_start().starts_with("$ "))
        } else {
            lines
                .first()
                .is_some_and(|(_, line)| line.trim_start().starts_with("$ "))
        };
        let before = out.examples.len();
        let leading = scan_leading_unowned(&reader, &lines, block.info.as_deref());
        if has_dollar {
            if !leading.lines.is_empty()
                && (leading.found_command || leading.has_unowned_dollar)
                && let Some(prev) = pending
            {
                mark_example_unowned(&mut out, prev, source_label, &leading.lines);
            }
            pending = process_dollar_block(
                &reader,
                &block,
                &lines,
                &line_spans,
                &mut out,
                previous_example,
            );
            previous_example = last_active_example(&out, before);
            continue;
        }
        if !block.fenced {
            continue;
        }
        if !leading.lines.is_empty()
            && leading.found_command
            && let Some(prev) = pending
        {
            mark_example_unowned(&mut out, prev, source_label, &leading.lines);
        }
        let shell = is_shell_fence_name(block.info.as_deref());
        let mut from_next_shell_fence = false;
        if let Some(pidx) = pending {
            if shell {
                let has_project_call = lines.iter().any(|(line_no, line)| {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') || is_output_label(trimmed) {
                        return false;
                    }
                    matches!(
                        classify_line(
                            root,
                            location,
                            console_scripts,
                            source_label,
                            *line_no,
                            line,
                            block.info.as_deref(),
                        ),
                        LineKind::ReadInvocation | LineKind::UnreadableInvocation(_)
                    )
                });
                if !has_project_call {
                    if let Some(example) = out.examples.get_mut(pidx) {
                        attach_block_output(
                            example,
                            &lines,
                            false,
                            Some(resolved_location(source_label, block.opening_line)),
                            true,
                            &line_spans,
                        );
                    }
                    pending = None;
                    previous_example = Some(pidx);
                    continue;
                }
                from_next_shell_fence = true;
            } else if let Some(example) = out.examples.get_mut(pidx) {
                attach_block_output(example, &lines, false, None, false, &line_spans);
                pending = None;
                previous_example = Some(pidx);
                continue;
            }
        }
        pending = process_no_dollar_block(
            &reader,
            &block,
            &lines,
            &line_spans,
            &mut out,
            from_next_shell_fence,
        );
        previous_example = last_active_example(&out, before);
    }
    out
}

fn parse_resolved_readme(
    root: &Path,
    config: &Config,
    location: &ProgramLocation,
) -> ResolvedReadme {
    let mut out = ResolvedReadme::default();
    for usage_path in &config.usage_paths {
        let relative = usage_path.to_string_lossy().replace('\\', "/");
        let Some(path) = crate::tools::path_guard::resolve_existing(root, &relative).ok() else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let parsed = parse_resolved_text(root, location, &config.console_scripts, &text, &relative);
        out.examples.extend(parsed.examples);
        out.headings.extend(parsed.headings);
        out.fence_lines.extend(parsed.fence_lines);
    }
    out
}

#[derive(Debug, Clone)]
pub(super) struct ExampleDecision {
    pub(super) result: ExampleResult,
    expected_claim: Vec<String>,
    claim_matched: bool,
    comment_unverified_lines: Vec<usize>,
    standard_error: bool,
}

pub(super) fn decide_example_result(
    example: &ResolvedExample,
    observation: Option<&Observation>,
    matched_once: bool,
    frozen_strict: bool,
) -> ExampleDecision {
    let mut result = example.result;
    let mut decision = ExampleDecision {
        result,
        expected_claim: Vec::new(),
        claim_matched: false,
        comment_unverified_lines: Vec::new(),
        standard_error: false,
    };
    if example.p3 {
        decision.result = ExampleResult::P3Line;
        return decision;
    }
    if example.unreadable.is_some() || example.invocation.is_none() {
        decision.result = if example.expected.is_empty()
            && example.comments.is_empty()
            && !example.output_context
            && example.unowned_lines.is_empty()
        {
            result = ExampleResult::UsageOnly;
            result
        } else {
            result = ExampleResult::NotVerified;
            result
        };
        return decision;
    }
    let Some(observation) = observation else {
        decision.result = if example.expected.is_empty()
            && example.comments.is_empty()
            && !example.output_context
            && !example.from_output_region
            && example.unowned_lines.is_empty()
        {
            result = ExampleResult::UsageOnly;
            result
        } else {
            result = ExampleResult::NotVerified;
            result
        };
        return decision;
    };
    let stdout_lines = observation
        .stdout
        .text
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect::<Vec<_>>();
    let stderr_lines = observation
        .stderr
        .text
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect::<Vec<_>>();
    let mut expected = example.expected.clone();
    for comment in &example.comments {
        if observation.exit_code == Some(0) && stdout_lines.iter().any(|line| line == &comment.body)
        {
            expected.push(comment.body.clone());
        } else {
            decision.comment_unverified_lines.push(comment.line);
        }
    }
    let exit_ok = observation.exit_code == Some(0);
    let stdout_missing = expected
        .iter()
        .filter(|claim| !stdout_lines.iter().any(|line| line == *claim))
        .collect::<Vec<_>>();
    let all_missing_on_stderr = !stdout_missing.is_empty()
        && stdout_missing
            .iter()
            .all(|claim| stderr_lines.iter().any(|line| line == *claim));
    let some_missing_on_stderr = !stdout_missing.is_empty()
        && stdout_missing
            .iter()
            .any(|claim| stderr_lines.iter().any(|line| line == *claim));
    let matched = exit_ok
        && expected
            .iter()
            .all(|claim| stdout_lines.iter().any(|line| line == claim));
    decision.expected_claim = expected.clone();
    decision.claim_matched = !expected.is_empty() && matched;
    if all_missing_on_stderr {
        decision.standard_error = true;
        decision.result = ExampleResult::NotVerified;
        return decision;
    }
    if some_missing_on_stderr {
        decision.result = ExampleResult::Mismatched;
        return decision;
    }
    let has_unowned = !example.unowned_lines.is_empty();
    decision.result = if expected.is_empty() {
        if !decision.comment_unverified_lines.is_empty() || !exit_ok || has_unowned {
            result = ExampleResult::NotVerified;
            result
        } else {
            result = ExampleResult::UsageOnly;
            result
        }
    } else if has_unowned {
        result = ExampleResult::NotVerified;
        result
    } else if matched && decision.comment_unverified_lines.is_empty() {
        result = ExampleResult::Matched;
        result
    } else if matched {
        result = ExampleResult::NotVerified;
        result
    } else if example.strict || frozen_strict || matched_once {
        result = ExampleResult::Mismatched;
        result
    } else {
        result = ExampleResult::NotVerified;
        result
    };
    decision
}

#[derive(Debug, Default)]
struct ResolvedSummary {
    unverified_lines: Vec<String>,
    unverified_output_lines: Vec<String>,
    unverified_usage_only_lines: Vec<String>,
    fence_unverified_lines: Vec<String>,
    read_as_command_lines: Vec<String>,
}

impl ResolvedSummary {
    fn sort_dedup(&mut self) {
        self.unverified_lines.sort_unstable();
        self.unverified_lines.dedup();
        self.unverified_output_lines.sort_unstable();
        self.unverified_output_lines.dedup();
        self.unverified_usage_only_lines.sort_unstable();
        self.unverified_usage_only_lines.dedup();
        self.fence_unverified_lines.sort_unstable();
        self.fence_unverified_lines.dedup();
        self.read_as_command_lines.sort_unstable();
        self.read_as_command_lines.dedup();
    }
}

fn summarize_without_observations(
    readme: &ResolvedReadme,
    strict_by_example: &[bool],
) -> ResolvedSummary {
    let mut summary = ResolvedSummary::default();
    for (index, example) in readme.examples.iter().enumerate() {
        let location = resolved_location(&example.source, example.line);
        if example.from_output_region {
            summary.read_as_command_lines.push(location.clone());
        }
        let decision = decide_example_result(
            example,
            None,
            false,
            strict_by_example.get(index).copied().unwrap_or(false),
        );
        match decision.result {
            ExampleResult::P3Line => summary.unverified_lines.push(location),
            ExampleResult::UsageOnly => {
                if example.unreadable.is_some() {
                    summary.unverified_usage_only_lines.push(location);
                }
            }
            ExampleResult::NotVerified => {
                for unowned in &example.unowned_lines {
                    summary.unverified_lines.push(unowned.clone());
                    summary.unverified_output_lines.push(unowned.clone());
                }
                if example.shell_next_fence {
                    summary.fence_unverified_lines.push(
                        example
                            .fence_location
                            .clone()
                            .unwrap_or_else(|| location.clone()),
                    );
                } else if example.unreadable.is_some()
                    || example.output_context
                    || !example.expected.is_empty()
                    || example.from_output_region
                    || example.invocation.is_none()
                {
                    summary.unverified_output_lines.push(location);
                }
                for comment_line in &decision.comment_unverified_lines {
                    summary
                        .unverified_output_lines
                        .push(resolved_location(&example.source, *comment_line));
                }
            }
            ExampleResult::Matched | ExampleResult::Mismatched => {}
        }
    }
    summary.sort_dedup();
    summary
}

pub(super) fn run_resolved(root: &Path, config: &Config) -> anyhow::Result<Report> {
    validate_config(root, config)?;
    let location = config
        .location
        .as_ref()
        .context("resolved CLI probe is missing its program location")?;
    let mut readme = parse_resolved_readme(root, config, location);
    let request = parse_resolved_text(
        root,
        location,
        &config.console_scripts,
        &config.request_text,
        "request",
    );
    readme.examples.extend(request.examples);
    readme.headings.extend(request.headings);
    let entry = location.entrypoint.clone();
    let all_unverified_readme_lines = unverified_readme_lines_for(&readme, &[]);
    let readable_indices = readme
        .examples
        .iter()
        .enumerate()
        .filter(|(_, example)| {
            !example.p3 && example.unreadable.is_none() && example.invocation.is_some()
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let normal_index = readable_indices.first().copied();
    if config.freeze_binding && config.run_key.as_deref().is_none_or(str::is_empty) {
        let summary = summarize_without_observations(&readme, &[]);
        let binding = CaseBinding {
            entry,
            cases: Vec::new(),
            launch_form: LaunchForm::DirectPath,
            console_script: None,
            run_key: None,
        };
        let failure_kinds = vec![
            "cli_case_binding:run_key_missing".to_string(),
            "required_check_not_run:C1".to_string(),
            "required_check_not_run:C2".to_string(),
            "required_check_not_run:C3".to_string(),
            "required_check_not_run:C4".to_string(),
        ];
        let report = Report {
            capability_id: "cli_probe".to_string(),
            status: "failed".to_string(),
            ok: false,
            binding_intact: false,
            c1_ok: false,
            c4_ok: false,
            binding,
            observations: Vec::new(),
            output_claims: Vec::new(),
            failure_kinds,
            unverified_lines: summary.unverified_lines,
            unverified_readme_lines: all_unverified_readme_lines,
            resolved_unverified_output_lines: summary.unverified_output_lines,
            resolved_unverified_usage_only_lines: summary.unverified_usage_only_lines,
            resolved_heading_lines: readme.headings.clone(),
            resolved_fence_unverified_lines: summary.fence_unverified_lines,
            resolved_read_as_command_lines: summary.read_as_command_lines,
        };
        write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
        return Ok(report);
    }
    let normal_invocation =
        normal_index.and_then(|index| readme.examples[index].invocation.clone());
    let mut cases = Vec::new();
    if let Some(index) = normal_index {
        cases.push(bound_case_from_example(
            "normal".to_string(),
            &readme.examples[index],
        ));
    }
    cases.push(invalid_bound_case());
    for (index, example) in readme.examples.iter().enumerate() {
        if Some(index) == normal_index {
            continue;
        }
        cases.push(bound_case_from_example(
            format!("example-{}", index + 1),
            example,
        ));
    }
    let candidate = CaseBinding {
        entry: entry.clone(),
        cases,
        launch_form: normal_invocation
            .as_ref()
            .map(|invocation| invocation.launch_form)
            .unwrap_or_default(),
        console_script: normal_invocation
            .as_ref()
            .and_then(|invocation| invocation.console_script.clone()),
        run_key: if config.freeze_binding {
            config.run_key.clone()
        } else {
            None
        },
    };
    let resolution = if config.freeze_binding {
        freeze_resolved_binding(
            root,
            &candidate,
            &readme,
            config.run_key.as_deref(),
            config.prior_check_ran,
        )?
    } else {
        FrozenBindingResolution {
            binding: candidate,
            binding_intact: true,
            matched_once_by_example: vec![false; readme.examples.len()],
            strict_by_example: readme.examples.iter().map(|e| e.strict).collect(),
            case_index_by_example: vec![None; readme.examples.len()],
        }
    };
    let binding = resolution.binding;
    let binding_intact = resolution.binding_intact;
    let matched_once_by_example = resolution.matched_once_by_example;
    let strict_by_example = resolution.strict_by_example;
    let case_index_by_example = resolution.case_index_by_example;
    let Some(normal_index) = normal_index else {
        let summary = summarize_without_observations(&readme, &strict_by_example);
        let mut failure_kinds = vec![
            "cli_case_binding:cases_missing".to_string(),
            "required_check_not_run:C1".to_string(),
            "required_check_not_run:C2".to_string(),
            "required_check_not_run:C3".to_string(),
            "required_check_not_run:C4".to_string(),
        ];
        if !binding_intact {
            failure_kinds.push("cli_case_binding_changed".to_string());
        }
        let report = Report {
            capability_id: "cli_probe".to_string(),
            status: "failed".to_string(),
            ok: false,
            binding_intact,
            c1_ok: false,
            c4_ok: false,
            binding,
            observations: Vec::new(),
            output_claims: Vec::new(),
            failure_kinds,
            unverified_lines: summary.unverified_lines,
            unverified_readme_lines: all_unverified_readme_lines,
            resolved_unverified_output_lines: summary.unverified_output_lines,
            resolved_unverified_usage_only_lines: summary.unverified_usage_only_lines,
            resolved_heading_lines: readme.headings.clone(),
            resolved_fence_unverified_lines: summary.fence_unverified_lines,
            resolved_read_as_command_lines: summary.read_as_command_lines,
        };
        write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
        return Ok(report);
    };
    let binding_invocation = Invocation {
        entry: PathBuf::from(&binding.entry),
        launch_form: binding.launch_form,
        console_script: binding.console_script.clone(),
    };
    let normal_case = binding.cases.iter().find(|case| case.id == "normal");
    let invalid_case = binding.cases.iter().find(|case| case.id == "invalid");
    let normal_args = normal_case
        .map(|case| case.args.clone())
        .unwrap_or_default();
    let normal_stdin = normal_case.and_then(|case| case.stdin.clone()).or_else(|| {
        readme
            .examples
            .iter()
            .find(|example| example.unreadable.is_none() && example.args == normal_args)
            .and_then(|example| example.stdin.clone())
    });
    let mut observations = Vec::new();
    if binding_intact
        && binding.cases.len() >= REQUIRED_BOUND_CASES
        && let (Some(normal_case), Some(invalid_case)) = (normal_case, invalid_case)
    {
        observations.push(observe_invocation(
            root,
            &binding_invocation,
            &normal_case.args,
            normal_stdin.as_deref(),
            config.timeout,
            "normal",
        )?);
        observations.push(observe_invocation(
            root,
            &binding_invocation,
            &invalid_case.args,
            normal_stdin.as_deref(),
            config.timeout,
            "invalid",
        )?);
        observations.push(observe_invocation(
            root,
            &binding_invocation,
            &normal_case.args,
            normal_stdin.as_deref(),
            config.timeout,
            "normal-rerun",
        )?);
    }
    let c1_ok = observations.len() == 3
        && observations[0].exit_code == Some(0)
        && observations[1].exit_code.is_some_and(|code| code != 0);
    let c4_ok = observations.len() == 3 && equivalent(&observations[0], &observations[2]);
    let mut summary = ResolvedSummary::default();
    let mut output_claims = Vec::new();
    let mut matched_examples = vec![false; readme.examples.len()];
    let mut verified_examples = Vec::new();
    for (index, example) in readme.examples.iter().enumerate() {
        let location = resolved_location(&example.source, example.line);
        if example.from_output_region {
            summary.read_as_command_lines.push(location.clone());
        }
        let matched_once = matched_once_by_example.get(index).copied().unwrap_or(false);
        let frozen_strict = strict_by_example.get(index).copied().unwrap_or(false);
        let needs_observe = !example.p3
            && example.unreadable.is_none()
            && example.invocation.is_some()
            && (!example.expected.is_empty()
                || !example.comments.is_empty()
                || example.from_output_region);
        let observation = if needs_observe {
            if index == normal_index && !observations.is_empty() {
                Some(observations[0].clone())
            } else {
                let invocation = example
                    .invocation
                    .as_ref()
                    .expect("readable example invocation");
                Some(observe_invocation(
                    root,
                    invocation,
                    &example.args,
                    example.stdin.as_deref(),
                    config.timeout,
                    &format!("output-claim-{}", index + 1),
                )?)
            }
        } else {
            None
        };
        let decision =
            decide_example_result(example, observation.as_ref(), matched_once, frozen_strict);
        match decision.result {
            ExampleResult::P3Line => {
                summary.unverified_lines.push(location);
            }
            ExampleResult::UsageOnly => {
                if example.unreadable.is_some() {
                    summary.unverified_usage_only_lines.push(location);
                }
            }
            ExampleResult::Matched | ExampleResult::Mismatched => {
                let matched = decision.result == ExampleResult::Matched;
                if matched {
                    matched_examples[index] = true;
                    if binding_intact && !observations.is_empty() {
                        verified_examples.push(index);
                    }
                }
                let nearest_miss = (!matched)
                    .then(|| observation.as_ref().map(|obs| obs.stdout.text.clone()))
                    .flatten();
                output_claims.push(OutputClaimBinding {
                    claim: decision.expected_claim.join("\n"),
                    matched,
                    nearest_miss,
                    source: Some(location),
                    observation,
                });
            }
            ExampleResult::NotVerified => {
                if decision.standard_error {
                    summary
                        .unverified_output_lines
                        .push(format!("{location} (standard error)"));
                    for comment_line in &decision.comment_unverified_lines {
                        summary
                            .unverified_output_lines
                            .push(resolved_location(&example.source, *comment_line));
                    }
                    continue;
                }
                for unowned in &example.unowned_lines {
                    summary.unverified_lines.push(unowned.clone());
                    summary.unverified_output_lines.push(unowned.clone());
                }
                if !decision.expected_claim.is_empty() && decision.claim_matched {
                    matched_examples[index] = true;
                    output_claims.push(OutputClaimBinding {
                        claim: decision.expected_claim.join("\n"),
                        matched: true,
                        nearest_miss: None,
                        source: Some(location.clone()),
                        observation,
                    });
                }
                if example.shell_next_fence && !decision.claim_matched {
                    summary.fence_unverified_lines.push(
                        example
                            .fence_location
                            .clone()
                            .unwrap_or_else(|| location.clone()),
                    );
                } else if !example.p3 {
                    let add_example_line = example.unreadable.is_some()
                        || example.output_context
                        || (!decision.claim_matched
                            && !example.expected.is_empty()
                            && !example.shell_next_fence)
                        || (decision.expected_claim.is_empty()
                            && decision.comment_unverified_lines.is_empty()
                            && example.invocation.is_some());
                    if add_example_line {
                        summary.unverified_output_lines.push(location);
                    }
                }
                for comment_line in &decision.comment_unverified_lines {
                    summary
                        .unverified_output_lines
                        .push(resolved_location(&example.source, *comment_line));
                }
            }
        }
    }
    summary.sort_dedup();
    let unverified_readme_lines = unverified_readme_lines_for(&readme, &verified_examples);
    let mut binding = binding;
    if config.freeze_binding
        && binding_intact
        && config.run_key.as_deref().is_some_and(|key| !key.is_empty())
    {
        let mut changed = false;
        for (index, matched) in matched_examples.iter().enumerate() {
            if *matched
                && let Some(case_index) = case_index_by_example[index]
                && !binding.cases[case_index].matched_once
            {
                binding.cases[case_index].matched_once = true;
                changed = true;
            }
            if let Some(case_index) = case_index_by_example[index] {
                let strict = readme.examples[index].strict
                    || strict_by_example.get(index).copied().unwrap_or(false);
                if strict && !binding.cases[case_index].strict {
                    binding.cases[case_index].strict = true;
                    changed = true;
                }
            }
        }
        if changed {
            write_json(
                root,
                &evidence_relative(root, "cli-case-binding.json"),
                &binding,
            )?;
        }
    }
    let mut failure_kinds = Vec::new();
    if !binding_intact {
        failure_kinds.push("cli_case_binding_changed".to_string());
    }
    if observations.is_empty() {
        if !binding_intact {
            failure_kinds.push("required_check_not_run:C1".to_string());
            failure_kinds.push("required_check_not_run:C4".to_string());
        }
    } else {
        if !c1_ok {
            failure_kinds.push("cli_probe_polarity_violation".to_string());
        }
        if !c4_ok {
            failure_kinds.push("cli_rerun_mismatch".to_string());
        }
    }
    let claims_failed = output_claims.iter().any(|claim| !claim.matched);
    let ok = failure_kinds.is_empty()
        && !claims_failed
        && summary.unverified_output_lines.is_empty()
        && summary.fence_unverified_lines.is_empty();
    let status = if ok { "pass" } else { "failed" };
    let report = Report {
        capability_id: "cli_probe".to_string(),
        status: status.to_string(),
        ok,
        binding_intact,
        c1_ok,
        c4_ok,
        binding,
        observations,
        output_claims,
        failure_kinds,
        unverified_lines: summary.unverified_lines,
        unverified_readme_lines,
        resolved_unverified_output_lines: summary.unverified_output_lines,
        resolved_unverified_usage_only_lines: summary.unverified_usage_only_lines,
        resolved_heading_lines: readme.headings.clone(),
        resolved_fence_unverified_lines: summary.fence_unverified_lines,
        resolved_read_as_command_lines: summary.read_as_command_lines,
    };
    write_json(root, &evidence_relative(root, "cli-probe.json"), &report)?;
    Ok(report)
}
