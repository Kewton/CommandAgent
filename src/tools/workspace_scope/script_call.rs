//! The one form of a shell script call that the container scope relaxes
//! (Issue #1660): `[cd DIR &&] bash|sh FILE [ARGS]`, then output to a file,
//! `2>&1`, and pipes to reading programs. The content of FILE is not checked,
//! as for the direct call `./FILE`.
//!
//! A text that is not this form keeps the checks it had.

use std::path::{Component, Path};

use super::bash_grammar::{
    Folder, Item, Operator, Script, Simple, Word, is_literal, lex, reads_as_stage,
    simple_is_readable, tokens_are_readable,
};
use super::paths;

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
        && !text.ends_with('/')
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
