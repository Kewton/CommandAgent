//! The one form of a shell script call that the container scope relaxes
//! (Issue #1660): `[cd DIR &&] bash|sh FILE [ARGS]`, then output to a file,
//! `2>&1`, and pipes to reading programs. The content of FILE is not checked,
//! as for the direct call `./FILE`.
//!
//! A text that is not this form keeps the checks it had.

use std::path::{Component, Path};

use super::bash_grammar::{
    Folder, Item, Operator, Script, Simple, Word, first_program, invocation, is_literal, is_shell,
    lex, reads_as_stage, simple_is_readable, tokens_are_readable,
};
use super::paths;
use crate::tools::bash::BashPathConfinementRejection;

/// What the reason of a refused shell form starts with. The repeat limit counts
/// every refusal that starts so as one.
pub(crate) const SHELL_REFUSAL: &str = "shell form not relaxed";

const KIND: &str = "bash_path_confinement_error: ";
/// What stands between our words of a refusal and the text it had before. Our
/// words hold the name of a shell of the fixed list and no other part of the
/// command, so the first one of a refusal is this one.
const EARLIER: &str = " Path check: ";

/// The error that a refusal of [`refusal_of`] was before this Issue: the key of
/// the second repeat count is made from it.
pub(crate) fn earlier_error(error: &str) -> Option<String> {
    if !is_refusal(error) {
        return None;
    }
    let (_, earlier) = error.split_once(EARLIER)?;
    Some(format!("{KIND}{earlier}"))
}

/// Whether an error is a refusal that [`refusal_of`] wrote: the mark stands at
/// its start, not in a path that it names.
pub(crate) fn is_refusal(error: &str) -> bool {
    error
        .strip_prefix(KIND)
        .and_then(|reason| reason.strip_prefix(SHELL_REFUSAL))
        .is_some_and(|rest| rest.starts_with([' ', ':']))
}

/// The parts of a text in this form.
struct Form {
    script: Script,
    folder: Option<String>,
    file: String,
}

/// A call of an existing regular file.
pub(super) struct ScriptCall {
    /// The words that are compared with the protected places.
    pub(super) script: Script,
    /// FILE as written, where it is in the workspace and leads out of it.
    pub(super) leads_out: Option<String>,
}

/// Whether the text is this form. The file system is not read.
pub(crate) fn is_form(text: &str) -> bool {
    form(text).is_some()
}

/// The call, when the text is this form, DIR is a folder of the workspace
/// without a link, and FILE is a file that exists.
pub(super) fn find(text: &str, root: &Path) -> Option<ScriptCall> {
    let Form {
        script,
        folder,
        file,
    } = form(text)?;
    let root = Folder::new(root);
    let base = match &folder {
        Some(folder) => entered(&root, folder)?,
        None => root.clone(),
    };
    let found = base.enter(&file);
    let is_inside =
        |path: &Path| path.starts_with(&root.spelled) || path.starts_with(&root.resolved);
    let leads_out = is_inside(&found.spelled) && !found.resolved.starts_with(&root.resolved);
    if !leads_out {
        let is_file = std::fs::metadata(&found.resolved).is_ok_and(|found| found.is_file());
        if !is_file || !found.resolved.starts_with(&root.resolved) {
            return None;
        }
    }
    Some(ScriptCall {
        script,
        leads_out: leads_out.then_some(file),
    })
}

/// The folder of `cd`, when it is in the workspace and no link leads to it from
/// there.
fn entered(root: &Folder, folder: &str) -> Option<Folder> {
    let next = root.enter(folder);
    let below = next
        .spelled
        .strip_prefix(&root.spelled)
        .or_else(|_| next.spelled.strip_prefix(&root.resolved))
        .ok()?;
    let without_links = paths::normalize_absolute(&root.resolved.join(below));
    (next.resolved == without_links && next.resolved.is_dir()).then_some(next)
}

fn form(text: &str) -> Option<Form> {
    let text = text.trim_matches([' ', '\t', '\n']);
    // The reader gives a `;` at the end and a newline the same item.
    if text.ends_with(';') {
        return None;
    }
    let script = lex(text).ok().filter(tokens_are_readable)?;
    let (folder, rest) = match script.items.as_slice() {
        [
            Item::Command(first),
            Item::Operator(Operator::And),
            rest @ ..,
        ] => (Some(folder_of(first)?), rest),
        items => (None, items),
    };
    let [Item::Command(call), stages @ ..] = rest else {
        return None;
    };
    let file = file_of(call)?;
    if !are_reading_stages(stages) {
        return None;
    }
    Some(Form {
        folder,
        file,
        script,
    })
}

/// DIR of `cd DIR`.
fn folder_of(command: &Simple) -> Option<String> {
    let [cd, folder] = command.words.as_slice() else {
        return None;
    };
    // A `/` at the end of DIR changes neither the folder nor its links.
    let folder = path_of(folder)?;
    (command.redirects.is_empty() && is_plain(cd, "cd") && !folder.starts_with('-'))
        .then_some(folder)
}

/// FILE of `bash FILE [ARGS]`.
fn file_of(command: &Simple) -> Option<String> {
    let [shell, operands @ ..] = command.words.as_slice() else {
        return None;
    };
    let file = path_of(operands.first()?)?;
    if !(is_plain(shell, "bash") || is_plain(shell, "sh"))
        || file.starts_with(['-', '+'])
        || file.ends_with('/')
        || !operands.iter().chain(&command.redirects).all(is_literal)
    {
        return None;
    }
    // What the direct call of FILE would not read is not read here either.
    let direct = Simple {
        words: operands.to_vec(),
        redirects: command.redirects.clone(),
    };
    simple_is_readable(&direct).then_some(file)
}

/// The word `text`, unquoted and without an escape.
fn is_plain(word: &Word, text: &str) -> bool {
    !word.has_quotes && is_literal(word) && word.text() == text
}

/// A literal path that the shell and the kernel resolve alike.
fn path_of(word: &Word) -> Option<String> {
    let text = word.text();
    let is_alike = !text.is_empty()
        && !word.has_home_prefix()
        && !Path::new(&text)
            .components()
            .any(|part| part == Component::ParentDir);
    (is_literal(word) && is_alike).then_some(text)
}

/// Whether each `| program` reads a pipe and runs no other command.
fn are_reading_stages(items: &[Item]) -> bool {
    items.chunks(2).all(|stage| {
        matches!(
            stage,
            [Item::Operator(Operator::Pipe), Item::Command(reader)]
                if reader
                    .words
                    .iter()
                    .chain(&reader.redirects)
                    .all(|word| word.subs.is_empty())
                    && reads_as_stage(reader)
        )
    })
}

/// The reason the model gets for a shell form that the path check refused under
/// the container scope: a command with a shell in it, or a refusal of the shell
/// text as a whole for a command that runs `source`, `.`, `eval` or `alias`. It holds the word where there is one, the kind of reason,
/// how to go on, and then the refusal of the check. Of the command, only the
/// name of the shell goes into it. `earlier` is the text that the caller showed
/// before, without the kind in front.
pub(crate) fn refusal_of(
    command: &str,
    rejection: &BashPathConfinementRejection,
    relaxation_possible: bool,
    earlier: &str,
) -> Option<String> {
    super::snapshot()?;
    // A display placeholder has its own count and advice.
    if rejection.operation == "placeholder path" {
        return None;
    }
    let (word, kind, has_cd) = match shell_of(command) {
        Some(shell) => (format!(" (`{}`)", shell.name), shell.kind, shell.has_cd),
        None if rejection.is_of_shell_text() && runs_shell_builtin(command) => {
            (String::new(), NOT_A_CALL, false)
        }
        None => return None,
    };
    let (kind, advice) = if relaxation_possible {
        let after_cd = if has_cd {
            " After a `cd`, write `cd DIR && bash FILE`."
        } else {
            ""
        };
        let advice = if kind == ARGUMENT {
            "Put the part with the shell name into a call of its own, with no `/` in it (for a file of a folder DIR of the workspace, `cd DIR && ..` first).".to_string()
        } else {
            format!(
                "Call a script of the workspace as `bash FILE [ARGS]`, or run it directly as `./FILE` (it needs the execute bit).{after_cd}"
            )
        };
        (kind, advice)
    } else {
        (
            "this step does not relax shell calls",
            "Run a script of the workspace directly as `./FILE` (it needs the execute bit)."
                .to_string(),
        )
    };
    Some(format!(
        "{SHELL_REFUSAL}{word}: {kind}. {advice}{EARLIER}{earlier}"
    ))
}

/// The reason for a script call that the scope itself refuses, and that the
/// path check answered before this Issue with `earlier`, when it refused it.
pub(crate) fn refused_call(command: &str, reason: &str, earlier: Option<&str>) -> String {
    let word = shell_of(command)
        .map(|shell| format!(" (`{}`)", shell.name))
        .unwrap_or_default();
    // The reason names a file, which must not move where the earlier text starts.
    // No part of the new word can join with its neighbours to form the mark.
    let reason = reason.replace("Path check:", "Path-check:");
    let earlier = earlier
        .map(|earlier| format!("{EARLIER}{earlier}"))
        .unwrap_or_default();
    format!("{SHELL_REFUSAL}{word}: {reason}{earlier}")
}

/// The command words that run or name shell text without a shell of the list.
const BUILTINS: &[&str] = &["source", ".", "eval", "alias"];

/// Whether a command word of the text is one of [`BUILTINS`], also behind
/// `builtin` or `command`.
fn runs_shell_builtin(command: &str) -> bool {
    fn in_item(item: &Item) -> bool {
        let in_script = |script: &Script| script.items.iter().any(in_item);
        match item {
            Item::Command(command) => {
                first_program(&command.words)
                    .is_some_and(|at| BUILTINS.contains(&command.words[at].text().as_str()))
                    || command
                        .words
                        .iter()
                        .chain(&command.redirects)
                        .flat_map(|word| &word.subs)
                        .any(in_script)
            }
            Item::Group(group) => in_script(group),
            Item::Operator(_) => false,
        }
    }
    match lex(command) {
        Ok(script) => script.items.iter().any(in_item),
        // A text that cannot be read: the first piece of each of its parts.
        Err(_) => command
            .split(|ch: char| ";|&()`\n".contains(ch))
            .any(|part| {
                part.split_whitespace()
                    .find(|piece| !matches!(*piece, "builtin" | "command") && !piece.contains('='))
                    .is_some_and(|piece| BUILTINS.contains(&piece.trim_matches(['\'', '"'])))
            }),
    }
}

/// The first shell of a command, and why that command is not the call form.
struct Shell {
    name: String,
    kind: &'static str,
    has_cd: bool,
}

const SPELLING: &str =
    "only the plain words `bash` and `sh` at the start of the command are relaxed";
const ARGUMENT: &str = "a shell name stands as an argument";
const QUOTED: &str = "a quoted word holds a space or a shell character";
const NOT_A_CALL: &str = "the shell text cannot be read as a call of a script";
const INPUT: &str = "the shell reads its commands from a pipe";
const OPTION: &str = "an option, or no file, stands after the shell";
const NOT_LITERAL: &str = "a word is not literal, or holds `..`";
const JOINED: &str = "another command is joined to the call";
const CONSTRUCT: &str = "it uses a redirect or a construct that the call form does not take";
const NOT_PLAIN: &str = "the file or folder is not a plain one of the workspace";

fn shell_of(command: &str) -> Option<Shell> {
    let name_of = |text: &str| text.rsplit('/').next().unwrap_or(text).to_string();
    let Ok(script) = lex(command) else {
        // A text that cannot be read still names its shell.
        let name = command
            .split(|ch: char| ch.is_whitespace() || "()`;|&<>'\"".contains(ch))
            .find(|piece| super::bash_grammar::is_shell_name(piece))?;
        return Some(Shell {
            name: name_of(name),
            kind: CONSTRUCT,
            has_cd: false,
        });
    };
    let items = &script.items;
    let at = items.iter().position(|item| first_shell(item).is_some())?;
    let name = name_of(&first_shell(&items[at])?);
    let has_cd = items.iter().any(|item| {
        matches!(item, Item::Command(command) if command.words.first().is_some_and(|word| word.text() == "cd"))
    });
    let kind = match &items[at] {
        Item::Command(call) => match call.words.iter().position(is_shell) {
            Some(0) => kind_of_call(&script, at, call),
            // Behind `env`, `timeout` or an assignment it is still the program.
            Some(_) if invocation(&call.words).is_some_and(|run| is_shell(run.program)) => SPELLING,
            Some(_) => ARGUMENT,
            None => JOINED,
        },
        _ => JOINED,
    };
    Some(Shell { name, kind, has_cd })
}

/// The first shell word of an item, also in a group or a substitution.
fn first_shell(item: &Item) -> Option<String> {
    let in_script = |script: &Script| script.items.iter().find_map(first_shell);
    match item {
        Item::Command(command) => command
            .words
            .iter()
            .find(|word| is_shell(word))
            .map(Word::text)
            .or_else(|| {
                command
                    .words
                    .iter()
                    .chain(&command.redirects)
                    .flat_map(|word| &word.subs)
                    .find_map(in_script)
            }),
        Item::Group(group) => in_script(group),
        Item::Operator(_) => None,
    }
}

/// Why the command at `at`, which starts with a shell, is not the call form.
fn kind_of_call(script: &Script, at: usize, call: &Simple) -> &'static str {
    let items = &script.items;
    if !(is_plain(&call.words[0], "bash") || is_plain(&call.words[0], "sh")) {
        return SPELLING;
    }
    if at > 0 && matches!(items[at - 1], Item::Operator(Operator::Pipe)) {
        return INPUT;
    }
    let Some(file) = call.words.get(1) else {
        return OPTION;
    };
    if file.text().starts_with(['-', '+']) {
        return OPTION;
    }
    if call.words[2..].iter().any(is_shell) {
        return ARGUMENT;
    }
    if call.words.iter().any(Word::is_quoted_text) {
        return QUOTED;
    }
    let file_is_no_plain_path = path_of(file).is_none();
    if file_is_no_plain_path || !call.words.iter().chain(&call.redirects).all(is_literal) {
        return NOT_LITERAL;
    }
    let before_is_cd = match &items[..at] {
        [] => true,
        [Item::Command(cd), Item::Operator(Operator::And)] => folder_of(cd).is_some(),
        _ => false,
    };
    if !before_is_cd || !are_reading_stages(&items[at + 1..]) {
        return JOINED;
    }
    if !tokens_are_readable(script) {
        return CONSTRUCT;
    }
    NOT_PLAIN
}
