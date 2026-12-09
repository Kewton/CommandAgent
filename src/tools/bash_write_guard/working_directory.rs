//! Working-directory candidates for the Bash write-target inspector (Issue #568).
//!
//! The inspector judges a relative path against the workspace root, but a
//! command may `cd`/`pushd` first and the shell then resolves that relative path
//! against the changed directory. When the destination is a symlink that leaves
//! the workspace, a root-relative judgement misses it and the write (or read)
//! escapes.
//!
//! [`inspect`] walks the lexed tokens and builds the set of working directories
//! the command could run in. A table program's option value that names a
//! working directory (`tar -C DIR`, `git -C DIR`, `env -C DIR`, ...) is read by
//! [`super::option_directory`] and added the same way. It starts at the
//! workspace root and *adds* each determinable `cd`/`pushd` destination instead
//! of replacing, so a subshell, a
//! pipeline, or a `||` branch that keeps the old directory cannot hide the root
//! candidate. A destination whose value cannot be read statically (`$`,
//! backquotes, `~`, a glob, `..`, `-`, or an empty `cd`) adds nothing. A command
//! that mixes a `cd` with `CDPATH`, a loop, or a function definition is flagged
//! `undecidable`, and the caller refuses its relative writes. A destination that
//! holds a glob or brace metacharacter adds nothing and is flagged
//! `glob_destination` too, so the caller refuses the relative paths after it
//! even when the workspace root is the only candidate (Issue #635).
//!
//! The lexical analysis (`shell_tokens`, `ShellToken`) and the prefix
//! `Resolution` are not changed here: this module only reads their output.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::command_prefix::{self, Resolution};
use super::{
    ShellToken, WordToken, command_word_tokens, option_directory, positional_operands, shell_tokens,
};
use crate::tools::bash::path_tokens::CrMode;

/// Upper bound on the working-directory candidates. Consecutive distinct `cd`
/// destinations can double the set at each step, so past this bound the
/// destination is treated as undeterminable instead of expanded further.
const MAX_CANDIDATES: usize = 64;

/// The working-directory candidates and derived checks for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inspection {
    /// Candidate working directories. `""` is the workspace root; every other
    /// entry is a workspace-relative path, or an absolute path for an absolute
    /// `cd`/`pushd` destination.
    pub(crate) bases: Vec<String>,
    /// `cd`/`pushd` destinations joined onto the candidates that preceded them,
    /// to be confined exactly like a write target.
    pub(crate) targets: Vec<String>,
    /// A `cd`/`pushd`/`popd` destination cannot be determined: `CDPATH` or
    /// `DIRSTACK` can redirect it, a loop or function definition can repeat or
    /// defer it, or its candidate set passed [`MAX_CANDIDATES`]. Relative paths
    /// after it must be refused.
    pub(crate) undecidable: bool,
    /// A `cd`/`pushd` destination holds a glob or brace metacharacter
    /// (`* ? [ ] { }`), so the directory it names cannot be read from its
    /// spelling and no candidate beyond the workspace root is added (Issue
    /// #635). Relative paths after it must be refused even though the workspace
    /// root is the only candidate.
    pub(crate) glob_destination: bool,
    /// The word that raised [`Self::glob_destination`] (a `cd`/`pushd`
    /// destination, or a table program's option value whose value cannot be
    /// determined). It is the reason path for the `/`-less refusal below, so the
    /// message names the destination rather than the following command word
    /// (Issue #637).
    pub(crate) glob_destination_word: Option<String>,
    /// Literal relative read words (from segments that are not a working
    /// directory change). The second stage of the inspector joins these onto
    /// every candidate.
    pub(crate) relative_words: Vec<String>,
    /// The read words counted when the working directory is undecidable (Issue
    /// #580): `relative_words` without the program word, reserved words, and
    /// options, which name no file. It is the full `relative_words` when the
    /// mark comes from an ambiguous expansion or a glob destination.
    pub(crate) undecidable_words: Vec<String>,
    /// Executed glob words seen in the command. If a working-directory candidate
    /// carries literal glob/brace characters (e.g. Next.js `[id]`), joining an
    /// executed glob word onto it is unverifiable (Issue #643 reviewer blocker).
    pub(crate) executed_glob_words: Vec<String>,
}

impl Inspection {
    /// An inspection that has seen nothing yet: the workspace root candidate and
    /// no `cd` destination.
    fn empty() -> Self {
        Inspection {
            bases: vec![String::new()],
            targets: Vec::new(),
            undecidable: false,
            glob_destination: false,
            glob_destination_word: None,
            relative_words: Vec::new(),
            undecidable_words: Vec::new(),
            executed_glob_words: Vec::new(),
        }
    }

    /// Unions another reading of the same command (Issue #613). The candidates,
    /// `cd` targets, and relative words are combined, and the undecidable mark
    /// holds if either reading raised it, so the union is never looser than one
    /// reading alone.
    fn merge(&mut self, other: Inspection) {
        for base in other.bases {
            if !self.bases.contains(&base) {
                self.bases.push(base);
            }
        }
        self.targets.extend(other.targets);
        self.relative_words.extend(other.relative_words);
        self.undecidable_words.extend(other.undecidable_words);
        for word in other.executed_glob_words {
            if !self.executed_glob_words.contains(&word) {
                self.executed_glob_words.push(word);
            }
        }
        self.undecidable |= other.undecidable;
        self.glob_destination |= other.glob_destination;
        if self.glob_destination_word.is_none() {
            self.glob_destination_word = other.glob_destination_word;
        }
    }

    /// Whether a `cd`/`pushd` added a candidate beyond the workspace root.
    pub(crate) fn has_working_directory(&self) -> bool {
        self.bases.iter().any(|base| !base.is_empty())
    }

    /// Whether any non-root working-directory candidate base contains glob or
    /// brace metacharacters (Issue #643 reviewer blocker).
    pub(crate) fn has_pattern_bases(&self) -> bool {
        self.bases.iter().any(|base| is_pattern_base(base))
    }

    /// Whether the command combines a pattern-bearing candidate base with any
    /// executed glob word in the command, making downstream relative write
    /// targets unverifiable (Issue #643 write-side blocker).
    pub(crate) fn rejects_relative_writes(&self) -> bool {
        self.has_pattern_bases() && !self.executed_glob_words.is_empty()
    }

    /// Whether combining `path` with a pattern-bearing candidate base is an
    /// unverifiable pattern-on-pattern combination (Issue #643 reviewer blocker).
    pub(crate) fn is_unverifiable_expansion(&self, path: &str, expands: bool) -> bool {
        if !self.has_pattern_bases() {
            return false;
        }
        let clean_path = path.strip_prefix("./").unwrap_or(path);
        expands
            || self.executed_glob_words.iter().any(|word| {
                let clean_word = word.strip_prefix("./").unwrap_or(word);
                clean_word == clean_path
                    || clean_word.strip_prefix("of=") == Some(clean_path)
                    || clean_word.strip_prefix("--target-directory=") == Some(clean_path)
            })
    }

    /// The base-joined forms of a relative path, excluding the root form that
    /// the caller already judged on its own.
    pub(crate) fn relative_variants(&self, path: &str) -> Vec<String> {
        self.bases
            .iter()
            .filter(|base| !base.is_empty())
            .map(|base| join(base, path))
            .collect()
    }

    /// The base-joined forms of a relative path, each with whether the base
    /// carries a glob or brace metacharacter (Issue #1309). The second-stage
    /// read-word check uses the read-only literal proof for a literal base and
    /// keeps the expansion proof for a pattern-bearing one.
    pub(crate) fn all_variants_with_pattern(&self, path: &str) -> Vec<(bool, String)> {
        self.bases
            .iter()
            .map(|base| (is_pattern_base(base), join(base, path)))
            .collect()
    }
}

/// Reads the working-directory candidates out of a command.
pub(crate) fn inspect(command: &str, root: Option<&Path>) -> Inspection {
    let Some(view) = super::super::shell_lexical::write_guard_view(command) else {
        // The shell text cannot be read, so no working-directory change can be
        // modelled; relative writes after it must be refused (Issue #576).
        let mut inspection = Inspection::empty();
        inspection.undecidable = true;
        return inspection;
    };
    // An ambiguous double-quoted expansion desyncs the quote state. Keep the
    // candidates the existing scan obtained and mark the inspection undecidable,
    // so the protected-path variants stay visible but relative writes are still
    // refused (Issue #585).
    let ambiguous = view.ambiguous_expansion;
    // Issue #613: a carriage return is an ordinary word character in Bash. Read
    // the text that way too and union the candidates, so a `cd` destination
    // whose name holds a `\r` still adds the directory the shell changes into.
    // The two readings coincide when the text has no `\r`.
    let mut inspection = walk(&view.text, ambiguous, CrMode::Separator, root);
    if view.text.contains('\r') {
        inspection.merge(walk(&view.text, ambiguous, CrMode::WordChar, root));
    }
    inspection
}

/// The working-directory walk of one reading of the elided text (Issue #613).
fn walk(text: &str, ambiguous: bool, cr_mode: CrMode, root: Option<&Path>) -> Inspection {
    let mut inspection = Inspection::empty();
    let Some(tokens) = shell_tokens(text, cr_mode) else {
        // The elided text of an ambiguous expansion can leave an unterminated
        // quote, so the walk cannot run. Keep the ambiguity signal anyway: the
        // design promise "an ambiguous expansion is undecidable" must hold on
        // this early-return path too (Issue #587).
        inspection.undecidable = ambiguous;
        return inspection;
    };

    for token in &tokens {
        if let ShellToken::Word(word) = token
            && word.executed_glob
        {
            inspection.executed_glob_words.push(word.text.clone());
        }
    }

    let mut has_cd = false;
    let mut glob_destination: Option<String> = None;
    let mut cdpath = false;
    let mut dirstack = false;
    // Issue #580: the lenient read-word count holds only when every candidate
    // working directory is known to stay inside the workspace root. A
    // non-empty `CDPATH`, any `DIRSTACK` mention, and a destination that cannot
    // be read from its spelling each make the directory unknowable.
    let mut cdpath_unsafe = false;
    let mut unknown_destination = false;
    let mut literal_targets: Vec<String> = Vec::new();
    let mut loop_keyword = false;
    let mut loop_count = 0usize;
    let mut for_rounds: Option<usize> = None;
    let mut function_keyword = false;
    for word in tokens.iter().filter_map(word_token) {
        if names_variable(&word.text, "CDPATH") {
            cdpath = true;
            cdpath_unsafe |= word.text != "CDPATH=";
        }
        if names_variable(&word.text, "DIRSTACK") {
            dirstack = true;
        }
        // Issue #1309: a quoted `for`/`function`/... is an operand or display
        // text, not a shell keyword. The `CDPATH`/`DIRSTACK` name checks above
        // stay quote-blind on purpose: a quoted name still sets the variable.
        if !word.quoted && matches!(word.text.as_str(), "for" | "while" | "until" | "select") {
            loop_keyword = true;
            loop_count += 1;
        }
        if !word.quoted && word.text == "function" {
            function_keyword = true;
        }
    }
    if has_unquoted_function_parentheses(text) {
        function_keyword = true;
    }

    // Issue #930: a spelling whose every occurrence is a proven data word (a
    // read-only program, a pattern, display text) names no file, so it is not
    // re-checked against the working-directory candidates either.
    let data_only = crate::tools::bash::argument_roles::data_only_words(text, cr_mode);
    let mut overflow = false;
    let mut file_words: Vec<String> = Vec::new();
    for segment in tokens.split(|token| *token == ShellToken::SegmentEnd) {
        let word_tokens = command_word_tokens(segment);
        let words: Vec<&str> = word_tokens.iter().map(|word| word.text.as_str()).collect();
        if words.is_empty() {
            continue;
        }
        // Issue #637: a table program's working-directory option value
        // (`tar -C DIR`, `git -C DIR`, `env -C DIR`, `sudo -D DIR`, ...) is a
        // candidate exactly like a `cd` destination. The raw segment words are
        // read because `env -C`/`sudo -D` never resolve to a `Program` and a
        // table program can sit behind a prefix.
        collect_option_directories(
            &word_tokens,
            &words,
            &mut inspection,
            &mut glob_destination,
            &mut overflow,
            root,
            &mut literal_targets,
        );
        let resolution = command_prefix::resolve(&words);
        if declares_variable(&resolution, "CDPATH") {
            cdpath = true;
            cdpath_unsafe = true;
        }
        if declares_variable(&resolution, "DIRSTACK") {
            dirstack = true;
        }
        // A working-directory change is consumed by the candidate walk below;
        // its program and operands are not reads, so they do not feed the
        // second-stage read check.
        let cwd_program = matches!(
            &resolution,
            Resolution::Program { program, .. }
                if matches!(program.as_str(), "cd" | "pushd" | "popd")
        );
        if !cwd_program {
            let is_data = |word: &str| words.contains(&word) && data_only.contains(word);
            for word in &words {
                if is_relative_word(word) && !is_data(word) {
                    inspection.relative_words.push((*word).to_string());
                }
            }
            file_words.extend(
                file_reading_words(&words, &resolution)
                    .into_iter()
                    .filter(|word| !is_data(word)),
            );
            file_words.extend(redirect_target_words(segment));
        }
        let Resolution::Program {
            program, arguments, ..
        } = resolution
        else {
            continue;
        };
        if program == "for" {
            for_rounds = literal_for_rounds(&arguments);
        }
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        match program.as_str() {
            "cd" => {
                let target = positional_operands(&arguments).first().copied();
                // Issue #1309: `cd <root>` and `cd .` leave the shell at the
                // workspace root. They add no candidate and are not a working
                // directory change, so `has_working_directory()` stays false
                // for a command built only from them. Earlier `cd` candidates
                // are never removed (the monotonic union is unchanged).
                if target.is_some_and(|target| is_root_destination(target, root)) {
                    continue;
                }
                has_cd = true;
                // `cd` with no operand goes to `$HOME`, which is not a candidate.
                unknown_destination |= target.is_none();
                if let Some(target) = target {
                    let token = find_operand_token(&word_tokens, target);
                    if is_literal_target(target, token, &inspection.bases, root) {
                        literal_targets.push(target.to_string());
                        if !overflow
                            && let Some(joined) = extend_literal(&mut inspection.bases, target)
                        {
                            inspection.targets.extend(joined);
                            overflow = inspection.bases.len() > MAX_CANDIDATES;
                        }
                    } else if is_glob_destination(target) {
                        mark_glob_destination(&mut glob_destination, target);
                    } else {
                        unknown_destination = true;
                    }
                }
            }
            "pushd" => {
                has_cd = true;
                let Some(target) = positional_operands(&arguments).first().copied() else {
                    continue;
                };
                // `pushd` with no operand and `pushd ±N` only rotate the
                // directory stack, which holds nothing beyond the candidates,
                // so they add no candidate. A `pushd` that names `--` reads the
                // word after it as a destination, so a leading `+`/`-` is a
                // directory name, not a stack position (Issue #637).
                let stack_rotation = !arguments.contains(&"--")
                    && (target.starts_with('+') || target.starts_with('-'));
                if stack_rotation {
                    continue;
                }
                let token = find_operand_token(&word_tokens, target);
                if is_literal_target(target, token, &inspection.bases, root) {
                    literal_targets.push(target.to_string());
                    if !overflow && let Some(joined) = extend_literal(&mut inspection.bases, target)
                    {
                        inspection.targets.extend(joined);
                        overflow = inspection.bases.len() > MAX_CANDIDATES;
                    }
                } else if is_glob_destination(target) {
                    mark_glob_destination(&mut glob_destination, target);
                } else {
                    unknown_destination = true;
                }
            }
            "popd" => {
                has_cd = true;
            }
            _ => {}
        }
    }

    inspection.glob_destination = glob_destination.is_some();
    inspection.glob_destination_word = glob_destination;
    inspection.undecidable = ambiguous
        || cdpath
        || dirstack
        || overflow
        || inspection.glob_destination
        || (has_cd && (loop_keyword || function_keyword));
    let stays_in_root = !unknown_destination
        && !cdpath_unsafe
        && !dirstack
        && root.is_some_and(|root| {
            let rounds = if function_keyword || loop_count > 1 {
                None
            } else if loop_count == 1 {
                for_rounds
            } else {
                Some(1)
            };
            targets_stay_in_root(&literal_targets, root, rounds)
        });
    inspection.undecidable_words = if ambiguous || inspection.glob_destination || !stays_in_root {
        inspection.relative_words.clone()
    } else {
        file_words
    };
    inspection
}

/// Whether a lexed word reads or sets the shell variable `name` (Issue #580):
/// a `$name`, `${name`, `${!name`, or `${#name` reference, or an assignment
/// `name=`, `name[i]=`, `name+=`. A word that only contains the name inside a
/// longer identifier (`MYDIRSTACK`) or as plain text does not. The words are
/// already de-quoted, so `"DIR"STACK[1]=` reads as the assignment it is.
fn names_variable(word: &str, name: &str) -> bool {
    // A bare name is a loop variable (`for CDPATH in sub`, `select DIRSTACK in`)
    // or a name handed to a builtin; refuse rather than guess.
    if word == name {
        return true;
    }
    let is_identifier = |ch: char| ch == '_' || ch.is_ascii_alphanumeric();
    word.match_indices(name).any(|(start, _)| {
        let before = &word[..start];
        let after = &word[start + name.len()..];
        if before.chars().next_back().is_some_and(is_identifier)
            || after.chars().next().is_some_and(is_identifier)
        {
            return false;
        }
        if ["$", "${", "${!", "${#"]
            .iter()
            .any(|opener| before.ends_with(opener))
        {
            return true;
        }
        let after = match after.strip_prefix('[') {
            Some(subscript) => subscript.split_once(']').map_or("", |(_, rest)| rest),
            None => after,
        };
        after.starts_with('=') || after.starts_with("+=")
    })
}

/// Programs whose arguments name shell variables rather than files.
const VARIABLE_PROGRAMS: &[&str] = &[
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "read",
    "unset",
    "printf",
    "mapfile",
    "readarray",
    "getopts",
    "let",
    "eval",
];

/// Whether the segment passes `name` to a variable-handling builtin
/// (`declare CDPATH`, `export DIRSTACK`, `read CDPATH`, `unset CDPATH`).
fn declares_variable(resolution: &Resolution, name: &str) -> bool {
    let Resolution::Program {
        program, arguments, ..
    } = resolution
    else {
        return false;
    };
    VARIABLE_PROGRAMS.contains(&program.as_str())
        && arguments.iter().any(|argument| {
            argument.match_indices(name).any(|(start, _)| {
                let is_identifier = |ch: char| ch == '_' || ch.is_ascii_alphanumeric();
                !argument[..start]
                    .chars()
                    .next_back()
                    .is_some_and(is_identifier)
                    && !argument[start + name.len()..]
                        .chars()
                        .next()
                        .is_some_and(is_identifier)
            })
        })
}

/// `cargo` flags that take no value and may precede the subcommand.
const CARGO_LEADING_FLAGS: &[&str] = &[
    "--locked",
    "--frozen",
    "--offline",
    "-q",
    "--quiet",
    "-v",
    "--verbose",
];

/// The words of one segment that can name a file to read (Issue #580). The
/// program word, reserved and prefix words, and options name none. A `for`,
/// `select`, or `case` word list is not read. A `cargo` subcommand (the first
/// non-option word, lowercase letters, digits, and `-` only) is not a file.
/// An option's value stays: `--name=VALUE`, and the value of an option word
/// that holds a `/`. After `--`, every word stays, even one that starts with
/// `-`.
fn file_reading_words(words: &[&str], resolution: &Resolution) -> Vec<String> {
    let mut found = Vec::new();
    let program_index = match resolution {
        Resolution::Program { arguments, .. } => words.len().checked_sub(arguments.len() + 1),
        _ => None,
    };
    let prefix_end = program_index.unwrap_or(words.len());
    for word in &words[..prefix_end] {
        let is_prefix_name =
            !matches!(command_prefix::resolve(&[word]), Resolution::Program { .. });
        if !is_prefix_name && is_relative_word(word) {
            found.push((*word).to_string());
        }
    }
    let Resolution::Program {
        program, arguments, ..
    } = resolution
    else {
        return found;
    };
    if matches!(program.as_str(), "for" | "select" | "case") {
        return found;
    }
    let mut after_options = false;
    let mut subcommand_pending = program == "cargo";
    for argument in arguments {
        let argument = argument.as_str();
        if after_options {
            if argument.starts_with('-') || is_relative_word(argument) {
                found.push(argument.to_string());
            }
        } else if argument == "--" {
            after_options = true;
            subcommand_pending = false;
        } else if argument.starts_with('-') {
            // Only a one-letter `-x` and a `--long` without `=` name no file.
            // A longer single-dash word may carry a value (`-fsecret`), and a
            // `--long=VALUE` keeps its value.
            if let Some(option) = argument.strip_prefix("--") {
                if let Some((_, value)) = option.split_once('=')
                    && !value.is_empty()
                    && !value.starts_with('/')
                {
                    found.push(value.to_string());
                }
            } else if argument.chars().count() > 2 {
                found.push(argument.to_string());
            }
            if !argument.contains('=') && !CARGO_LEADING_FLAGS.contains(&argument) {
                subcommand_pending = false;
            }
        } else if subcommand_pending && is_subcommand_name(argument) {
            subcommand_pending = false;
        } else {
            subcommand_pending = false;
            if is_read_argument(argument) {
                found.push(argument.to_string());
            }
        }
    }
    found
}

/// Whether a plain argument may name a file, or carry text (a `sh -c` script)
/// that does: a relative word, or a word holding whitespace, a backslash, or `=`.
fn is_read_argument(word: &str) -> bool {
    is_relative_word(word)
        || (!word.starts_with('-')
            && word.contains(|ch: char| ch.is_whitespace() || ch == '\\' || ch == '='))
}

/// The relative words after an input or output redirect, which name a file the
/// shell opens (`cat < secret`). A descriptor target (`2>&1`) names none.
fn redirect_target_words(segment: &[ShellToken]) -> Vec<String> {
    let mut found = Vec::new();
    let mut descriptor = false;
    let mut redirect = false;
    for token in segment {
        match token {
            ShellToken::OutputRedirect | ShellToken::InputRedirect => {
                redirect = true;
                descriptor = false;
            }
            ShellToken::DescriptorRedirect => {
                redirect = true;
                descriptor = true;
            }
            ShellToken::Word(word) if redirect => {
                redirect = false;
                let numeric = word.text.chars().all(|ch| ch.is_ascii_digit() || ch == '-');
                if is_relative_word(&word.text) && !(descriptor && numeric) {
                    found.push(word.text.clone());
                }
            }
            _ => redirect = false,
        }
    }
    found
}

/// How many times a `for VAR in WORDS` loop runs when every word is a plain
/// literal (no expansion, glob, or brace); `None` when the count is not known.
fn literal_for_rounds(arguments: &[String]) -> Option<usize> {
    let [_, keyword, items @ ..] = arguments else {
        return None;
    };
    (keyword == "in"
        && items
            .iter()
            .all(|item| !item.contains(['$', '`', '*', '?', '[', ']', '{', '}', '~'])))
    .then_some(items.len())
}

/// Whether every working-directory candidate the literal `cd`/`pushd`
/// destinations can produce stays inside the workspace root (Issue #580). The
/// destinations are replayed against the real directories: a candidate is the
/// canonical path of an existing directory, a destination that does not exist
/// extends nothing (the `cd` fails), and the replay repeats `rounds` times, or
/// until no new candidate appears when the count is unknown (`None`). A
/// candidate outside the root, or a replay past its bounds, is not proven.
fn targets_stay_in_root(targets: &[String], root: &Path, rounds: Option<usize>) -> bool {
    const MAX_CANDIDATES_REPLAY: usize = 4096;
    const MAX_ROUNDS: usize = 256;
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut bases: Vec<PathBuf> = vec![root.clone()];
    let mut seen: HashSet<PathBuf> = bases.iter().cloned().collect();
    let mut round = 0usize;
    loop {
        if rounds.is_some_and(|limit| round >= limit) {
            return true;
        }
        if round >= MAX_ROUNDS {
            return false;
        }
        round += 1;
        let before = seen.len();
        for target in targets {
            let joined: Vec<PathBuf> = if Path::new(target).is_absolute() {
                vec![PathBuf::from(target)]
            } else {
                bases.iter().map(|base| base.join(target)).collect()
            };
            for path in joined {
                let Ok(resolved) = path.canonicalize() else {
                    continue;
                };
                if !resolved.starts_with(&root) {
                    return false;
                }
                if seen.insert(resolved.clone()) {
                    if seen.len() > MAX_CANDIDATES_REPLAY {
                        return false;
                    }
                    bases.push(resolved);
                }
            }
        }
        if rounds.is_none() && seen.len() == before {
            return true;
        }
    }
}

fn is_subcommand_name(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// Records the first word that raises the glob-destination mark, so the
/// `/`-less refusal can name the destination instead of the next command word.
fn mark_glob_destination(slot: &mut Option<String>, word: &str) {
    if slot.is_none() {
        *slot = Some(word.to_string());
    }
}

/// Adds the candidates a table program's option value produces (Issue #637),
/// exactly like a `cd` destination: a value that cannot be read from its
/// spelling (a glob or brace, `$`, a backtick, `~`, a `..` component, an empty
/// value) adds no candidate and raises the glob-destination mark, so the
/// relative words after it are still refused.
fn collect_option_directories(
    word_tokens: &[&WordToken],
    words: &[&str],
    inspection: &mut Inspection,
    glob_destination: &mut Option<String>,
    overflow: &mut bool,
    root: Option<&Path>,
    literal_targets: &mut Vec<String>,
) {
    for value in option_directory::directories(words) {
        let token = find_option_token(word_tokens, &value);
        if is_literal_target(&value, token, &inspection.bases, root) {
            literal_targets.push(value.clone());
            if !*overflow && let Some(joined) = extend_literal(&mut inspection.bases, &value) {
                inspection.targets.extend(joined);
                *overflow = inspection.bases.len() > MAX_CANDIDATES;
            }
        } else if !is_determinable(&value) {
            mark_glob_destination(glob_destination, &value);
        }
    }
}

fn word_token(token: &ShellToken) -> Option<&WordToken> {
    match token {
        ShellToken::Word(word) => Some(word),
        _ => None,
    }
}

/// Whether the text holds an unquoted, empty parenthesis pair `(` ... `)`
/// (spaces and tabs allowed between), the parenthesis form of a shell function
/// definition (`f()`, `f ()`, `f ( )`, Issue #1309). A pair inside single or
/// double quotes, an escaped parenthesis, a `$(` expansion, and an arithmetic
/// `(( ... ))` are not a definition.
fn has_unquoted_function_parentheses(text: &str) -> bool {
    let mut single = false;
    let mut double = false;
    let mut escaped = false;
    let mut open = false;
    let mut previous: Option<char> = None;
    let mut previous_escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            previous = Some(ch);
            previous_escaped = true;
            continue;
        }
        if single {
            if ch == '\'' {
                single = false;
            }
            previous = Some(ch);
            previous_escaped = false;
            continue;
        }
        if double {
            match ch {
                '"' => double = false,
                '\\' => escaped = true,
                _ => {}
            }
            previous = Some(ch);
            previous_escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' => single = true,
            '"' => double = true,
            '(' => {
                // Fail closed (Issue #1309 review blocker): only an unescaped
                // `$(` command substitution and `((` arithmetic / `$(( ))` are
                // proven not to be a function definition. Every other unquoted
                // `(` may start one, whatever character precedes it (`:()`,
                // `f-()`, ...). An escaped `$` is a literal, not `$(`.
                let expansion = matches!(previous, Some('$' | '(')) && !previous_escaped;
                open = !expansion;
            }
            ')' if open => return true,
            ch if open && ch.is_whitespace() => {}
            _ => open = false,
        }
        previous = Some(ch);
        previous_escaped = false;
    }
    false
}

/// Whether a literal `cd` destination is the workspace root itself (`cd .`,
/// `cd <root>`), which changes no directory (Issue #1309). A spelling with a
/// parent component or a glob character is never normalized: canonicalizing it
/// could turn a different shell-resolved directory into the root base.
fn is_root_destination(target: &str, root: Option<&Path>) -> bool {
    if target == "." {
        return true;
    }
    if target.contains("..") || is_glob_destination(target) {
        return false;
    }
    if !Path::new(target).is_absolute() {
        return false;
    }
    let Some(root) = root else {
        return false;
    };
    let Ok(target) = Path::new(target).canonicalize() else {
        return false;
    };
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    target == root
}

fn find_operand_token<'a>(word_tokens: &[&'a WordToken], target: &str) -> Option<&'a WordToken> {
    word_tokens
        .iter()
        .copied()
        .find(|token| token.text == target)
}

fn find_option_token<'a>(word_tokens: &[&'a WordToken], value: &str) -> Option<&'a WordToken> {
    word_tokens.iter().copied().find(|token| {
        token.text == value
            || token.text.ends_with(value)
            || token.text.split('=').nth(1) == Some(value)
    })
}

/// Checks whether a `cd`/`pushd` or option directory destination can be treated
/// as a literal working directory candidate.
///
/// Rules (Issue #643, PM decision):
/// 1. Must be determinable: non-empty, != "-", no `$`, `` ` ``, `~`, and no `..` components.
/// 2. If it contains no glob or brace metacharacters (`* ? [ ] { }`), it is literal.
/// 3. If it contains glob/brace metacharacters:
///    - Every metacharacter must be quoted or escaped: `matching_token.executed_glob == false`.
///    - If it contains `*`, `?`, `{`, or `}`, a directory with that literal name must
///      actually exist on disk (checked against `bases` with `root`).
///    - Otherwise (only `[` and `]`, all quoted/escaped), it is literal.
fn is_literal_target(
    target: &str,
    token: Option<&WordToken>,
    bases: &[String],
    root: Option<&Path>,
) -> bool {
    if target.is_empty()
        || target == "-"
        || target.contains(['$', '`', '~'])
        || target.split('/').any(|component| component == "..")
    {
        return false;
    }
    if !is_glob_destination(target) {
        return true;
    }
    let Some(token) = token else {
        return false;
    };
    if token.executed_glob {
        return false;
    }
    if target.contains(['*', '?', '{', '}']) {
        let Some(root) = root else {
            return false;
        };
        let path = Path::new(target);
        if path.is_absolute() {
            path.is_dir()
        } else {
            bases
                .iter()
                .any(|base| root.join(base).join(target).is_dir())
        }
    } else {
        true
    }
}

/// Whether a `cd`/`pushd` destination is a literal path the inspector can join
/// onto the current candidates.
fn is_determinable(target: &str) -> bool {
    !target.is_empty()
        && target != "-"
        && !target.contains(['$', '`', '~', '*', '?', '[', ']', '{', '}'])
        && !target.split('/').any(|component| component == "..")
}

/// Whether a `cd`/`pushd` destination holds a glob or brace metacharacter, so
/// the directory it names cannot be read from its spelling (Issue #635). The
/// de-quoted text marks a quoted or escaped bracket (`cd "s[2]"`) the same way,
/// because the lexical read does not tell it apart from an executed one.
fn is_glob_destination(target: &str) -> bool {
    target.contains(['*', '?', '[', ']', '{', '}'])
}

/// Whether a working-directory candidate base contains glob or brace metacharacters
/// that would misdirect pattern expansion when combined with an executed glob word
/// (Issue #643 reviewer blocker).
pub(crate) fn is_pattern_base(base: &str) -> bool {
    !base.is_empty() && is_glob_destination(base)
}

/// Adds the candidates a literal destination produces and returns them for the caller
/// to confine.
fn extend_literal(bases: &mut Vec<String>, target: &str) -> Option<Vec<String>> {
    let joined: Vec<String> = if Path::new(target).is_absolute() {
        vec![target.to_string()]
    } else {
        bases.iter().map(|base| join(base, target)).collect()
    };
    let mut seen: HashSet<String> = bases.iter().cloned().collect();
    for path in &joined {
        if seen.insert(path.clone()) {
            bases.push(path.clone());
        }
    }
    Some(joined)
}

fn join(base: &str, path: &str) -> String {
    if base.is_empty() {
        path.to_string()
    } else {
        format!("{base}/{path}")
    }
}

/// Whether a word can be a literal relative path operand: no directory
/// separator, no expansion, no option, no assignment, and no whitespace.
fn is_relative_word(word: &str) -> bool {
    !word.is_empty()
        && word != "."
        && word != ".."
        && !word.starts_with('-')
        && !word.contains('/')
        && !word.contains(['$', '`', '~', '*', '?', '[', ']', '{', '}', '=', '\\'])
        && !word.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inspect(command: &str) -> Inspection {
        super::inspect(command, None)
    }

    fn bases(command: &str) -> Vec<String> {
        inspect(command).bases
    }

    /// Issue #1309 RC-2: a quoted `for`/`while`/`until`/`select`/`function`
    /// word and a parenthesis pair inside quotes are operands, not shell
    /// keywords, so they do not make the working directory undecidable.
    /// `cd .` and `cd <root>` are normalized to the existing root base.
    #[test]
    fn quoted_keywords_and_parens_do_not_mark_undecidable() {
        for command in [
            r#"cd sub && grep "function" file.py"#,
            r#"cd sub && grep "for" file.py"#,
            r#"cd sub && grep "while" file.py"#,
            r#"cd sub && grep "until" file.py"#,
            r#"cd sub && grep "select" file.py"#,
            r#"cd sub && python -c "import os; print(os.getcwd())""#,
            r#"cd sub && sed -i "s/a/b()/" file.py"#,
            r#"cd sub && sed -i "s/a/b ( )/" file.py"#,
            r#"cd sub && sed -i 's/a/b()/' file.py"#,
            r#"cd sub && echo "f()""#,
            // The explicit non-function openers stay open: `$(` command
            // substitution, `$(( ))` and `(( ))` arithmetic.
            r#"cd sub && echo $( )"#,
            r#"cd sub && echo $((1 + 2))"#,
        ] {
            assert!(!inspect(command).undecidable, "{command}");
        }
        // The quoted keyword still reaches the relative read check.
        assert!(
            inspect(r#"cd sub && grep "function" file.py"#)
                .relative_words
                .iter()
                .any(|word| word == "function")
        );

        // `cd .` stays at the root base and adds no working directory.
        assert_eq!(bases("cd ."), vec![String::new()]);
        assert!(!inspect("cd .").has_working_directory());
        assert!(!inspect("cd .").undecidable);
        assert_eq!(bases("cd sub && cd ."), vec!["", "sub"]);

        // `cd <root>` canonicalizes to the root base too.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let root = root.canonicalize().unwrap();
        let absolute_root = root.to_string_lossy().to_string();
        for command in [
            format!("cd {absolute_root} && python -c \"import os; print(os.getcwd())\""),
            format!("cd {absolute_root} && sed -i \"s/a/b()/\" file.py"),
        ] {
            let inspection = super::inspect(&command, Some(&root));
            assert_eq!(inspection.bases, vec![String::new()], "{command}");
            assert!(!inspection.has_working_directory(), "{command}");
            assert!(!inspection.undecidable, "{command}");
        }
    }

    /// Issue #1309 RC-2: a real unquoted function or loop keyword after a
    /// non-root `cd`, and a quoted `CDPATH`/`DIRSTACK` name, stay undecidable.
    #[test]
    fn unquoted_functions_and_quoted_cdpath_stay_undecidable() {
        for command in [
            "cd sub && f() { cd ..; }; f; cat secret",
            "cd sub && f () { cd ..; }; f; cat secret",
            "cd sub && f ( ) { cd ..; }; f; cat secret",
            "cd sub && f\n() { cd ..; }; f; cat secret",
            "cd sub && \"f\"() { cd ..; }; f; cat secret",
            "cd sub && 'f'() { cd ..; }; f; cat secret",
            "cd sub && function f { cd ..; }; f; cat secret",
            "cd sub && for i in 1; do true; done; cat secret",
            "cd sub && while false; do true; done; cat secret",
            "cd sub && until false; do true; done; cat secret",
            r#"cd sub && grep "CDPATH" file.py"#,
            "cd sub && export \"CDPATH\"=sub; cat secret",
            "cd sub && DIR\"STACK\"[1]=sub/link; popd; cat secret",
        ] {
            assert!(inspect(command).undecidable, "{command}");
        }
    }

    /// Issue #1309 review blocker: the parenthesis scan must be fail-closed for
    /// every shell word that can name a function, not only names ending in an
    /// identifier character. `:`, `f-`, `f.`, `f+`, `f@`, `f%`, and `f/` are
    /// all followed by an unquoted `()` here, so the definition is possible.
    #[test]
    fn unquoted_function_names_with_punctuation_stay_undecidable() {
        for name in [":", "f-", "f.", "f+", "f@", "f%", "f/"] {
            let command = format!("cd sub && {name}() {{ cd ..; }}; {name}; cat secret");
            assert!(inspect(&command).undecidable, "{command}");
        }
    }

    /// Issue #1309 review follow-up: `cd <root>/..` or `cd <root>/[x]` must not
    /// be normalized to the root base. Only the literal `.` and the canonical
    /// root spelling (without `..` or glob characters) count.
    #[test]
    fn root_destination_is_fail_closed_for_parent_and_glob_targets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("[id]")).unwrap();
        let root = root.canonicalize().unwrap();
        let root_text = root.to_string_lossy();

        assert!(is_root_destination(".", Some(&root)));
        assert!(is_root_destination(&root_text, Some(&root)));
        for target in [
            format!("{root_text}/.."),
            format!("{root_text}/sub/.."),
            format!("{root_text}/[id]/.."),
            format!("{root_text}/[id]"),
            format!("{root_text}/*"),
            format!("{root_text}/{{a,b}}"),
        ] {
            assert!(!is_root_destination(&target, Some(&root)), "{target}");
        }
    }

    #[test]
    fn working_directory_candidates_start_at_the_root() {
        let inspection = inspect("tee out.txt");
        assert_eq!(inspection.bases, vec![String::new()]);
        assert!(!inspection.has_working_directory());
        assert!(!inspection.undecidable);
        assert!(inspection.targets.is_empty());
    }

    #[test]
    fn working_directory_adds_determinable_destinations() {
        assert_eq!(bases("cd sub"), vec!["", "sub"]);
        assert_eq!(bases("cd -P sub"), vec!["", "sub"]);
        assert_eq!(bases("cd -- sub"), vec!["", "sub"]);
        assert_eq!(bases("cd ./sub"), vec!["", "./sub"]);
        assert_eq!(bases("cd sub/"), vec!["", "sub/"]);
        assert_eq!(bases("builtin cd sub"), vec!["", "sub"]);
        assert_eq!(bases("env cd sub"), vec!["", "sub"]);
        assert_eq!(bases("pushd sub"), vec!["", "sub"]);
        assert_eq!(bases("pushd -n sub"), vec!["", "sub"]);
    }

    #[test]
    fn working_directory_appends_instead_of_replacing() {
        assert_eq!(bases("cd a && cd b"), vec!["", "a", "b", "a/b"]);
        assert_eq!(bases("cd sub; cd sub"), vec!["", "sub", "sub/sub"]);
    }

    #[test]
    fn working_directory_records_targets_to_confine() {
        let inspection = inspect("cd sub && cd link");
        assert_eq!(inspection.targets, vec!["sub", "link", "sub/link"]);
    }

    #[test]
    fn working_directory_skips_undeterminable_destinations() {
        for command in [
            "cd", "cd ~", "cd ~/x", "cd ..", "cd ../x", "cd $VAR", "cd -",
        ] {
            let inspection = inspect(command);
            assert!(
                inspection.bases.iter().all(|base| base.is_empty()),
                "no candidate expected for `{command}`: {:?}",
                inspection.bases
            );
        }
        // An absolute destination is kept whole, not joined onto the root.
        assert_eq!(inspect("cd /tmp").bases, vec!["", "/tmp"]);
    }

    #[test]
    fn working_directory_pushd_rotations_do_not_add_candidates() {
        assert_eq!(bases("pushd +1"), vec![""]);
        assert_eq!(bases("pushd"), vec![""]);
        assert_eq!(bases("popd"), vec![""]);
    }

    #[test]
    fn working_directory_marks_cdpath_loops_and_functions_undecidable() {
        assert!(inspect("CDPATH=sub cd link && tee f").undecidable);
        assert!(inspect("export CDPATH=sub; cd link; tee f").undecidable);
        assert!(inspect("for i in 1; do cd sub; done; tee f").undecidable);
        assert!(inspect("f() { cd sub; }; f; tee f").undecidable);
        assert!(inspect("function f { cd sub; }").undecidable);
        assert!(!inspect("cd sub && tee link/f").undecidable);
        assert!(!inspect("for i in 1; do tee f; done").undecidable);
        assert!(!inspect("tee f").undecidable);
    }

    #[test]
    fn working_directory_collects_literal_relative_words() {
        let inspection = inspect("cd sub && grep -r x link");
        assert!(inspection.relative_words.contains(&"link".to_string()));
        assert!(!inspection.relative_words.contains(&"$VAR".to_string()));
        assert!(!inspection.relative_words.contains(&"-r".to_string()));
        assert!(!inspection.relative_words.contains(&"a/b".to_string()));
    }

    #[test]
    fn working_directory_marks_dirstack_undecidable() {
        assert!(inspect("pushd . ; DIRSTACK[1]=sub/link; popd; tee f").undecidable);
        assert!(inspect("DIRSTACK[1]=linked-outside; pushd +1").undecidable);
        assert!(!inspect("tee f").undecidable);
    }

    #[test]
    fn working_directory_marks_popd_loop_undecidable() {
        assert!(inspect("for i in 1; do popd; done; tee f").undecidable);
    }

    #[test]
    fn working_directory_caps_candidate_growth() {
        let command = (0..40)
            .map(|index| format!("cd d{index}"))
            .collect::<Vec<_>>()
            .join("; ");
        let inspection = inspect(&command);
        assert!(
            inspection.undecidable,
            "past the cap the destination is not determinable"
        );
        assert!(
            inspection.bases.len() <= MAX_CANDIDATES * 2,
            "candidate growth must stop at the cap: {}",
            inspection.bases.len()
        );
    }

    /// Issue #635: the cap check must count a jump that passes [`MAX_CANDIDATES`]
    /// without landing on it. Forty repeated `cd sub` add exactly one candidate
    /// each (lengths 2..=41), then a single `cd r` doubles the set to 82, which
    /// skips 64; the destination past the cap must still be undecidable. A `>`
    /// read as `==` never sees 64 and leaves the mark clear.
    #[test]
    fn working_directory_caps_a_growth_that_skips_the_bound() {
        let command = format!("{}cd r", "cd sub; ".repeat(40));
        let inspection = inspect(&command);
        assert!(
            inspection.bases.len() > MAX_CANDIDATES,
            "the fixture must pass the bound: {}",
            inspection.bases.len()
        );
        assert!(
            inspection.undecidable,
            "a candidate set that passed the bound without landing on it must be undecidable"
        );
    }

    /// Issue #637: the option-value walk shares the cap check with `cd`. Forty
    /// `git -C sub` values add exactly one candidate each (lengths 2..=41), then
    /// a single `git -C r` doubles the set to 82, which skips 64; the value past
    /// the cap must still be undecidable. A `>` read as `==` never sees 64 and
    /// leaves the mark clear.
    #[test]
    fn working_directory_caps_an_option_growth_that_skips_the_bound() {
        let command = format!("{}git -C r status", "git -C sub status; ".repeat(40));
        let inspection = inspect(&command);
        assert!(
            inspection.bases.len() > MAX_CANDIDATES,
            "the fixture must pass the bound: {}",
            inspection.bases.len()
        );
        assert!(
            inspection.undecidable,
            "an option candidate set that passed the bound without landing on it must be undecidable"
        );
    }

    #[test]
    fn working_directory_keeps_cwd_words_out_of_reads() {
        let inspection = inspect("cd sub && cat secret");
        assert!(!inspection.relative_words.contains(&"cd".to_string()));
        assert!(!inspection.relative_words.contains(&"sub".to_string()));
        assert!(inspection.relative_words.contains(&"secret".to_string()));
        assert!(inspect("cd d0; cd d1").relative_words.is_empty());
    }

    #[test]
    fn working_directory_variants_join_every_candidate() {
        let inspection = inspect("cd sub");
        assert_eq!(
            inspection.relative_variants("link/secret"),
            vec!["sub/link/secret"]
        );
        let variants: Vec<String> = inspection
            .all_variants_with_pattern("link")
            .into_iter()
            .map(|(_, joined)| joined)
            .collect();
        assert_eq!(variants, vec!["link".to_string(), "sub/link".to_string()]);
    }

    #[test]
    fn working_directory_keeps_candidates_for_quoted_expansion_but_undecidable() {
        // Issue #585: a double-quoted expansion with an inner quote desyncs the
        // quote state. The candidates the existing scan obtained must stay, and
        // the inspection must be marked undecidable so relative writes are still
        // refused.
        let inspection = inspect("cd tests && echo \"$(echo \"x\")\" ; tee spec.rs");
        assert!(inspection.bases.contains(&"tests".to_string()));
        assert!(inspection.undecidable);
        assert!(
            inspection.relative_words.contains(&"spec.rs".to_string()),
            "{:?}",
            inspection.relative_words
        );
        assert!(
            inspection
                .relative_variants("spec.rs")
                .contains(&"tests/spec.rs".to_string())
        );

        // A simple expansion inside double quotes is not ambiguous.
        assert!(!inspect("cd tests && echo \"$(git rev-parse --show-toplevel)\"").undecidable);
    }

    #[test]
    fn working_directory_holds_ambiguity_on_the_unterminated_early_return() {
        // Issue #587: the elided text of an ambiguous expansion can leave an
        // unterminated quote (`echo "$(echo`), so `shell_tokens` fails and the
        // walk returns before the `undecidable` OR. The ambiguity signal must
        // still reach `undecidable` on that early-return path, including when a
        // trailing backslash keeps the quote open.
        for command in [r#"echo "$(echo"#, "echo \"$(echo\\"] {
            let view = crate::tools::shell_lexical::write_guard_view(command)
                .unwrap_or_else(|| panic!("expected a view: {command:?}"));
            assert!(view.ambiguous_expansion, "{command:?}");
            assert!(
                super::super::shell_tokens(&view.text, CrMode::Separator).is_none(),
                "the fixture must take the early-return path: {command:?}"
            );
            assert!(
                inspect(command).undecidable,
                "cwd undecidable must hold the ambiguous mark: {command:?}"
            );
        }
    }

    /// Issue #613: `inspect` unions the historical carriage-return reading with
    /// the WordChar reading. `merge` must combine the candidates, the `cd`
    /// targets, the relative words, and OR the undecidable mark — emptying it,
    /// dropping the `!` in the base-dedup check, or turning the `|=` into `&=`
    /// each lose a value the WordChar reading alone found.
    #[test]
    fn working_directory_merge_unions_both_readings() {
        let mut merged = Inspection::empty();
        let mut word_char = Inspection::empty();
        word_char.bases.push("cr\rdir".to_string());
        word_char.targets.push("cr\rdir".to_string());
        word_char.relative_words.push("esc".to_string());
        word_char.undecidable = true;
        merged.merge(word_char);

        assert_eq!(merged.bases, vec![String::new(), "cr\rdir".to_string()]);
        assert_eq!(merged.targets, vec!["cr\rdir".to_string()]);
        assert_eq!(merged.relative_words, vec!["esc".to_string()]);
        assert!(
            merged.undecidable,
            "the undecidable mark of either reading must survive the union"
        );

        // A candidate already present is not added twice.
        let mut duplicate = Inspection::empty();
        duplicate.bases.push("cr\rdir".to_string());
        merged.merge(duplicate);
        assert_eq!(merged.bases, vec![String::new(), "cr\rdir".to_string()]);
    }

    /// Issue #635: the union of the two carriage-return readings must keep the
    /// glob-destination mark, so the caller's `/`-less word check still runs
    /// when only one reading saw a glob or brace destination. Reading the `|=`
    /// as `&=` clears the mark whenever the other reading did not raise it.
    #[test]
    fn working_directory_merge_keeps_the_glob_destination_mark() {
        let mut merged = Inspection::empty();
        let mut glob_reading = Inspection::empty();
        glob_reading.glob_destination = true;
        merged.merge(glob_reading);
        assert!(
            merged.glob_destination,
            "a glob destination in the other reading must survive the union"
        );

        let mut already_marked = Inspection::empty();
        already_marked.glob_destination = true;
        already_marked.merge(Inspection::empty());
        assert!(
            already_marked.glob_destination,
            "a union with a reading that saw no glob destination must not clear the mark"
        );
    }

    /// Issue #613: only the WordChar reading sees the `\r` in a `cd`
    /// destination, so the merged candidate is what keeps it. A `/`-less operand
    /// that is an outward symlink *inside* the CR-named directory is reached by
    /// no other route, so dropping the union would allow it.
    #[test]
    fn working_directory_keeps_carriage_return_cd_candidates() {
        let inspection = inspect("cd cr\rdir && cat esc");
        assert!(
            inspection.bases.contains(&"cr\rdir".to_string()),
            "the CR destination must be a candidate: {:?}",
            inspection.bases
        );
        assert!(
            inspection.targets.contains(&"cr\rdir".to_string()),
            "the CR destination must be confined: {:?}",
            inspection.targets
        );
        assert!(
            inspection.relative_words.contains(&"esc".to_string()),
            "the relative operand must stay visible: {:?}",
            inspection.relative_words
        );
    }
}
