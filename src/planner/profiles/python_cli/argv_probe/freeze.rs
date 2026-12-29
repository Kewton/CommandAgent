use super::resolved_reader::{ResolvedExample, ResolvedReadme, resolved_location};
use super::*;

fn invocation_matches(
    invocation: &Invocation,
    entry: &str,
    launch_form: LaunchForm,
    console_script: Option<&str>,
) -> bool {
    invocation.entry.to_string_lossy().replace('\\', "/") == entry
        && invocation.launch_form == launch_form
        && invocation.console_script.as_deref() == console_script
}

pub(super) fn bound_case_from_example(id: String, example: &ResolvedExample) -> BoundCase {
    let (launch_form, console_script) = example
        .invocation
        .as_ref()
        .map(|invocation| {
            (
                Some(invocation.launch_form),
                invocation.console_script.clone(),
            )
        })
        .unwrap_or((None, None));
    BoundCase {
        id,
        args: example.args.clone(),
        expected_stdout: example.expected.clone(),
        source: resolved_location(&example.source, example.line),
        stdin: example.stdin.clone(),
        comments: example
            .comments
            .iter()
            .map(|comment| comment.body.clone())
            .collect(),
        launch_form,
        console_script,
        unreadable: example.unreadable.clone(),
        raw: Some(example.raw.clone()),
        matched_once: false,
        strict: example.strict,
    }
}

pub(super) fn invalid_bound_case() -> BoundCase {
    BoundCase {
        id: "invalid".to_string(),
        args: vec![INVALID_OPTION.to_string()],
        expected_stdout: Vec::new(),
        source: "contract:deterministic-invalid-option".to_string(),
        stdin: None,
        comments: Vec::new(),
        launch_form: None,
        console_script: None,
        unreadable: None,
        raw: None,
        matched_once: false,
        strict: false,
    }
}

#[derive(Debug, Clone)]
pub(super) struct FrozenBindingResolution {
    pub(super) binding: CaseBinding,
    pub(super) binding_intact: bool,
    pub(super) matched_once_by_example: Vec<bool>,
    pub(super) strict_by_example: Vec<bool>,
    pub(super) case_index_by_example: Vec<Option<usize>>,
}

fn source_file_name(source: &str) -> &str {
    source
        .rsplit_once(':')
        .map(|(file, _)| file)
        .unwrap_or(source)
}

fn line_sequence_retained(frozen: &[String], current: &[String]) -> bool {
    let mut index = 0usize;
    for line in current {
        if index < frozen.len() && frozen[index] == *line {
            index += 1;
        }
    }
    index == frozen.len()
}

fn example_comment_bodies(example: &ResolvedExample) -> Vec<String> {
    example
        .comments
        .iter()
        .map(|comment| comment.body.clone())
        .collect()
}

fn frozen_case_retained(
    frozen: &BoundCase,
    example: &ResolvedExample,
    binding: &CaseBinding,
) -> bool {
    if source_file_name(&frozen.source) != source_file_name(&example.source) {
        return false;
    }
    if let Some(raw) = &frozen.raw
        && example.raw != *raw
    {
        return false;
    }
    if !line_sequence_retained(&frozen.expected_stdout, &example.expected) {
        return false;
    }
    if !line_sequence_retained(&frozen.comments, &example_comment_bodies(example)) {
        return false;
    }
    if frozen.unreadable.is_some() {
        return true;
    }
    if example.unreadable.is_some() {
        return false;
    }
    let Some(invocation) = example.invocation.as_ref() else {
        return false;
    };
    if frozen.args != example.args || frozen.stdin != example.stdin {
        return false;
    }
    if frozen.launch_form != Some(invocation.launch_form)
        || frozen.console_script != invocation.console_script
    {
        return false;
    }
    if frozen.id == "normal"
        && !invocation_matches(
            invocation,
            &binding.entry,
            binding.launch_form,
            binding.console_script.as_deref(),
        )
    {
        return false;
    }
    true
}

fn frozen_case_exact(frozen: &BoundCase, example: &ResolvedExample, binding: &CaseBinding) -> bool {
    source_file_name(&frozen.source) == source_file_name(&example.source)
        && frozen.raw.as_deref() == Some(example.raw.as_str())
        && frozen.expected_stdout == example.expected
        && frozen.comments == example_comment_bodies(example)
        && frozen_case_retained(frozen, example, binding)
}

fn activate_frozen_case(frozen: &mut BoundCase, example: &ResolvedExample, location: &str) {
    frozen.source = location.to_string();
    if frozen.unreadable.is_some()
        && example.unreadable.is_none()
        && let Some(invocation) = example.invocation.as_ref()
    {
        frozen.args = example.args.clone();
        frozen.stdin = example.stdin.clone();
        frozen.launch_form = Some(invocation.launch_form);
        frozen.console_script = invocation.console_script.clone();
        frozen.unreadable = None;
    }
    frozen.expected_stdout = example.expected.clone();
    frozen.comments = example_comment_bodies(example);
    frozen.strict = frozen.strict || example.strict;
    frozen.raw = Some(example.raw.clone());
}

fn unique_example_id(cases: &[BoundCase], counter: &mut usize) -> String {
    loop {
        let candidate = format!("example-{}", *counter);
        *counter += 1;
        if !cases.iter().any(|case| case.id == candidate) {
            return candidate;
        }
    }
}

pub(super) fn freeze_resolved_binding(
    root: &Path,
    candidate: &CaseBinding,
    readme: &ResolvedReadme,
    run_key: Option<&str>,
    prior_check_ran: bool,
) -> anyhow::Result<FrozenBindingResolution> {
    let example_count = readme.examples.len();
    let none_matches = vec![false; example_count];
    let none_strict = vec![false; example_count];
    let none_cases = vec![None; example_count];
    let Some(current_key) = run_key.filter(|key| !key.is_empty()) else {
        return Ok(FrozenBindingResolution {
            binding: candidate.clone(),
            binding_intact: false,
            matched_once_by_example: none_matches,
            strict_by_example: none_strict,
            case_index_by_example: none_cases,
        });
    };
    let path = evidence_dir(root).join("cli-case-binding.json");
    let relative = evidence_relative(root, "cli-case-binding.json");
    let existing = path
        .exists()
        .then(|| std::fs::read(&path).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<CaseBinding>(&bytes).ok())
        .filter(|frozen| frozen.run_key.as_deref() == Some(current_key));
    if existing.is_none() && prior_check_ran {
        return Ok(FrozenBindingResolution {
            binding: candidate.clone(),
            binding_intact: false,
            matched_once_by_example: none_matches,
            strict_by_example: none_strict,
            case_index_by_example: none_cases,
        });
    }

    let mut matched_once_by_example = vec![false; example_count];
    let mut strict_by_example = vec![false; example_count];
    let mut used = vec![false; example_count];
    let mut pre_pos_for_example: Vec<Option<usize>> = vec![None; example_count];
    let mut cases: Vec<BoundCase> = Vec::new();
    let mut entry = candidate.entry.clone();
    let mut top_launch_form = candidate.launch_form;
    let mut top_console_script = candidate.console_script.clone();
    let mut has_normal = false;

    if let Some(existing) = existing.as_ref() {
        let mut existing_positions = Vec::new();
        let mut frozen_cases = Vec::new();
        for (position, case) in existing.cases.iter().enumerate() {
            if case.id != "invalid" {
                existing_positions.push(position);
                frozen_cases.push(case.clone());
            }
        }
        let mut matched: Vec<Option<usize>> = vec![None; frozen_cases.len()];
        // Pair exact matches first so duplicate commands keep their identity.
        for (frozen_index, frozen_case) in frozen_cases.iter().enumerate() {
            for (example_index, example) in readme.examples.iter().enumerate() {
                if used[example_index] {
                    continue;
                }
                if frozen_case_exact(frozen_case, example, existing) {
                    used[example_index] = true;
                    matched[frozen_index] = Some(example_index);
                    break;
                }
            }
        }
        // Retention matches for the remaining cases and examples.
        for (frozen_index, frozen_case) in frozen_cases.iter().enumerate() {
            if matched[frozen_index].is_some() {
                continue;
            }
            for (example_index, example) in readme.examples.iter().enumerate() {
                if used[example_index] {
                    continue;
                }
                if frozen_case_retained(frozen_case, example, existing) {
                    used[example_index] = true;
                    matched[frozen_index] = Some(example_index);
                    break;
                }
            }
        }
        let intact = matched.iter().all(Option::is_some);
        if !intact {
            let mut case_index_by_example = vec![None; example_count];
            for (frozen_index, example_index) in matched.iter().enumerate() {
                if let Some(example_index) = *example_index {
                    matched_once_by_example[example_index] =
                        frozen_cases[frozen_index].matched_once;
                    strict_by_example[example_index] = frozen_cases[frozen_index].strict;
                    case_index_by_example[example_index] = Some(existing_positions[frozen_index]);
                }
            }
            return Ok(FrozenBindingResolution {
                binding: existing.clone(),
                binding_intact: false,
                matched_once_by_example,
                strict_by_example,
                case_index_by_example,
            });
        }
        entry = existing.entry.clone();
        top_launch_form = existing.launch_form;
        top_console_script = existing.console_script.clone();
        has_normal = existing.cases.iter().any(|case| case.id == "normal");
        for (frozen_index, example_index_opt) in matched.iter().enumerate() {
            let example_index = example_index_opt.expect("intact checked");
            let example = &readme.examples[example_index];
            let mut case = frozen_cases[frozen_index].clone();
            matched_once_by_example[example_index] = case.matched_once;
            activate_frozen_case(
                &mut case,
                example,
                &resolved_location(&example.source, example.line),
            );
            strict_by_example[example_index] = case.strict;
            let pre_pos = cases.len();
            cases.push(case);
            pre_pos_for_example[example_index] = Some(pre_pos);
        }
        if has_normal && entry.is_empty() {
            entry = candidate.entry.clone();
        }
    }

    let mut next_id = 1usize;
    for (example_index, example) in readme.examples.iter().enumerate() {
        if used[example_index] {
            continue;
        }
        let id = unique_example_id(&cases, &mut next_id);
        let case = bound_case_from_example(id, example);
        strict_by_example[example_index] = case.strict;
        let pre_pos = cases.len();
        cases.push(case);
        pre_pos_for_example[example_index] = Some(pre_pos);
    }

    if !has_normal
        && let Some(example_index) =
            readme
                .examples
                .iter()
                .enumerate()
                .find_map(|(index, example)| {
                    (pre_pos_for_example[index].is_some()
                        && !example.p3
                        && example.unreadable.is_none()
                        && example.invocation.is_some())
                    .then_some(index)
                })
    {
        let pre_pos = pre_pos_for_example[example_index].expect("checked present");
        let invocation = readme.examples[example_index]
            .invocation
            .as_ref()
            .expect("checked readable");
        cases[pre_pos].id = "normal".to_string();
        cases[pre_pos].launch_form = Some(invocation.launch_form);
        cases[pre_pos].console_script = invocation.console_script.clone();
        entry = candidate.entry.clone();
        top_launch_form = invocation.launch_form;
        top_console_script = invocation.console_script.clone();
        has_normal = true;
    }

    let normal_pre_pos = if has_normal {
        readme
            .examples
            .iter()
            .enumerate()
            .find_map(|(index, _)| {
                let pre_pos = pre_pos_for_example[index]?;
                (cases[pre_pos].id == "normal").then_some(pre_pos)
            })
            .or_else(|| cases.iter().position(|case| case.id == "normal"))
    } else {
        None
    };
    let old_len = cases.len();
    let mut new_pos_of_old = vec![0usize; old_len];
    let mut ordered = Vec::with_capacity(old_len + 1);
    if let Some(normal_pos) = normal_pre_pos {
        new_pos_of_old[normal_pos] = ordered.len();
        ordered.push(cases[normal_pos].clone());
    }
    ordered.push(invalid_bound_case());
    for old_pos in 0..old_len {
        if Some(old_pos) == normal_pre_pos {
            continue;
        }
        new_pos_of_old[old_pos] = ordered.len();
        ordered.push(cases[old_pos].clone());
    }
    let mut case_index_by_example = vec![None; example_count];
    for (example_index, pre_pos) in pre_pos_for_example.iter().enumerate() {
        if let Some(pre_pos) = *pre_pos {
            case_index_by_example[example_index] = Some(new_pos_of_old[pre_pos]);
        }
    }
    let binding = CaseBinding {
        entry,
        cases: ordered,
        launch_form: top_launch_form,
        console_script: top_console_script,
        run_key: Some(current_key.to_string()),
    };
    let changed = existing.as_ref().is_none_or(|existing| {
        existing.entry != binding.entry
            || existing.cases != binding.cases
            || existing.launch_form != binding.launch_form
            || existing.console_script != binding.console_script
            || existing.run_key != binding.run_key
    });
    if changed {
        write_json(root, &relative, &binding)?;
    }
    Ok(FrozenBindingResolution {
        binding,
        binding_intact: true,
        matched_once_by_example,
        strict_by_example,
        case_index_by_example,
    })
}
