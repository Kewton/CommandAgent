//! The `xargs` table of the container Bash checks. Its targets come from
//! another command, so a delete or move with `xargs` is refused before the
//! command is read any further.

use super::bash_grammar::{
    Item, Script, Simple, Word, base_name, has_receiver, invocation, is_shell, is_shell_name, lex,
    split_string,
};

const DELETE_OR_MOVE: &[&str] = &["rm", "mv", "unlink", "rmdir", "shred"];
const PREFIXES: &[&str] = &[
    "sudo", "env", "time", "nice", "nohup", "timeout", "command", "busybox", "setsid", "flock",
    "stdbuf", "ionice",
];
const KEYWORDS: &[&str] = &[
    "if", "elif", "while", "until", "then", "do", "else", "!", "{",
];
/// `xargs` options whose value is the next word.
const VALUE_OPTIONS: &[&str] = &[
    "--max-args",
    "--max-procs",
    "--max-chars",
    "--delimiter",
    "--arg-file",
    "--process-slot-var",
];
const VALUE_LETTERS: &str = "nIPLsdEaJRS";

/// Whether the text deletes, moves, or starts a shell with `xargs`.
pub(super) fn is_refused(text: &str) -> bool {
    match lex(text) {
        Ok(script) => {
            let runs_text = any_command(&script, &|simple| {
                simple.words.iter().any(is_shell) || has_receiver(&simple.words)
            });
            script_is_refused(&script, runs_text)
        }
        Err(_) => unlexed_text_is_refused(text),
    }
}

fn any_command(script: &Script, test: &dyn Fn(&Simple) -> bool) -> bool {
    script.items.iter().any(|item| match item {
        Item::Command(simple) => {
            test(simple)
                || words_and_targets(simple)
                    .flat_map(|word| &word.subs)
                    .any(|sub| any_command(sub, test))
        }
        Item::Group(group) => any_command(group, test),
        Item::Operator(_) => false,
    })
}

fn words_and_targets(simple: &Simple) -> impl Iterator<Item = &Word> {
    simple.words.iter().chain(&simple.redirects)
}

fn script_is_refused(script: &Script, runs_text: bool) -> bool {
    if runs_text && script.bodies.iter().any(|body| is_refused(body)) {
        return true;
    }
    script.items.iter().any(|item| match item {
        Item::Command(simple) => {
            xargs_arguments(&simple.words).is_some_and(arguments_are_refused)
                || words_and_targets(simple).any(|word| {
                    word.subs
                        .iter()
                        .any(|sub| script_is_refused(sub, runs_text))
                        || runs_text && word.has_quotes && is_refused(&run_text(word))
                })
        }
        Item::Group(group) => script_is_refused(group, runs_text),
        Item::Operator(_) => false,
    })
}

/// The words after `xargs` when it stands where a command starts.
fn xargs_arguments(words: &[Word]) -> Option<&[Word]> {
    let mut index = 0usize;
    let mut after_prefix = false;
    let mut after_option = false;
    let mut lock_file = false;
    while let Some(word) = words.get(index) {
        let text = word.text();
        let name = base_name(&text);
        if name == "xargs" {
            return Some(&words[index + 1..]);
        }
        let prefix = PREFIXES.contains(&name);
        let keyword = !after_prefix && KEYWORDS.contains(&text.as_str());
        let assignment = text.contains('=') && !text.starts_with('-');
        let value =
            word.is_option() || text == "-" || text.starts_with(|ch: char| ch.is_ascii_digit());
        let prefix_operand = after_prefix && (value || after_option || lock_file);
        if !prefix && !keyword && !assignment && !prefix_operand {
            return None;
        }
        after_option = after_prefix && word.is_option();
        // The operand of `flock` is a path.
        lock_file = name == "flock" || lock_file && value;
        after_prefix |= prefix;
        index += 1;
    }
    None
}

/// The text of a quoted word without an `env -S` that is joined to it.
fn run_text(word: &Word) -> String {
    split_string(word).unwrap_or_else(|| word.text())
}

fn is_target_name(text: &str) -> bool {
    DELETE_OR_MOVE.contains(&base_name(text)) || is_shell_name(text)
}

fn arguments_are_refused(arguments: &[Word]) -> bool {
    if arguments.iter().any(|word| is_target_name(&word.text())) {
        return true;
    }
    if invocation(&arguments[command_start(arguments)..])
        .is_some_and(|command| command.program.dynamic)
    {
        return true;
    }
    has_receiver(arguments)
        && arguments
            .iter()
            .filter(|word| word.has_quotes)
            .any(|word| unlexed_words(&run_text(word)).any(is_target_name))
}

/// Where the command of `xargs` starts, after its own options.
fn command_start(arguments: &[Word]) -> usize {
    let mut index = 0usize;
    while let Some(word) = arguments.get(index) {
        let text = word.text();
        if text == "--" {
            index += 1;
            break;
        }
        if !word.is_option() {
            break;
        }
        let takes_next = if text.starts_with("--") {
            VALUE_OPTIONS.contains(&text.as_str())
        } else {
            text.find(|ch| VALUE_LETTERS.contains(ch))
                .is_some_and(|at| at + 1 == text.len())
        };
        index += if takes_next { 2 } else { 1 };
    }
    index.min(arguments.len())
}

/// The words of a text that cannot be read in order.
pub(super) fn unlexed_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| ch.is_whitespace() || "'\"`;|&(){}<>$\\".contains(ch))
        .filter(|word| !word.is_empty())
}

fn unlexed_text_is_refused(text: &str) -> bool {
    unlexed_words(text)
        .skip_while(|word| base_name(word) != "xargs")
        .any(is_target_name)
}
