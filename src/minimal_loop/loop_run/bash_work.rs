//! Tells work from reading for a successful Bash command (Issue #1658).
//!
//! A command is reading only when every part of it, between `;`, `&&`, `||`,
//! `|`, `&`, and newlines, is a known reading command and nothing redirects to
//! a file. What cannot be classified is work.

use crate::minimal_loop::execution_progress::ExecutionProgress;

/// Commands that only read, whatever their arguments.
const READING: &[&str] = &[
    "[",
    "[[",
    "basename",
    "cat",
    "cd",
    "cmp",
    "column",
    "cut",
    "diff",
    "dirname",
    "du",
    "df",
    "echo",
    "egrep",
    "false",
    "fgrep",
    "file",
    "grep",
    "head",
    "id",
    "jq",
    "less",
    "ls",
    "md5sum",
    "more",
    "nl",
    "printenv",
    "printf",
    "pwd",
    "readlink",
    "realpath",
    "sha1sum",
    "sha256sum",
    "shasum",
    "stat",
    "tail",
    "test",
    "tr",
    "true",
    "type",
    "uname",
    "wc",
    "which",
    "whoami",
];

const READING_GIT: &[&str] = &[
    "blame",
    "diff",
    "grep",
    "log",
    "ls-files",
    "rev-parse",
    "show",
    "status",
];

/// Whether a Bash result is work: successful, new in this session, and not made
/// up only of reading commands.
pub(super) fn is_work(progress: ExecutionProgress, command: &str) -> bool {
    progress == ExecutionProgress::New && !is_reading_only(command)
}

fn is_reading_only(command: &str) -> bool {
    split_parts(command).is_some_and(|parts| parts.iter().all(|words| is_reading_part(words)))
}

/// The words of each part of `command`, quotes removed. `None` when the text
/// writes to a file or holds what this reader cannot follow.
fn split_parts(command: &str) -> Option<Vec<Vec<String>>> {
    let mut parts = Vec::new();
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let text = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => text.push(c),
                    }
                }
            }
            '"' => {
                let text = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '`' => return None,
                        '$' if chars.peek() == Some(&'(') => return None,
                        '\\' => text.push(chars.next()?),
                        c => text.push(c),
                    }
                }
            }
            '\\' => match chars.next()? {
                '\n' => {}
                c => word.get_or_insert_default().push(c),
            },
            '`' | '(' | ')' => return None,
            '#' if word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            '>' => {
                // A descriptor number before `>` belongs to the redirection.
                if word
                    .as_ref()
                    .is_some_and(|word| word.chars().all(|c| c.is_ascii_digit()))
                {
                    word = None;
                }
                words.extend(word.take());
                chars.next_if_eq(&'>');
                if chars.next_if_eq(&'&').is_some() {
                    chars.next_if(|c| c.is_ascii_digit() || *c == '-')?;
                    continue;
                }
                while chars.next_if_eq(&' ').is_some() {}
                let mut target = String::new();
                while let Some(c) = chars.next_if(|c| !" \t\n;&|<>".contains(*c)) {
                    target.push(c);
                }
                if !matches!(target.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr") {
                    return None;
                }
            }
            // `&>` is a redirection; its `>` is read next.
            '&' if chars.peek() == Some(&'>') => words.extend(word.take()),
            ';' | '&' | '|' | '\n' => {
                words.extend(word.take());
                parts.push(std::mem::take(&mut words));
            }
            ' ' | '\t' | '<' => words.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word.take());
    parts.push(words);
    Some(parts)
}

fn is_reading_part(words: &[String]) -> bool {
    let start = words.iter().position(|word| !is_assignment(word));
    let Some((name, args)) = start.and_then(|start| words[start..].split_first()) else {
        // An empty part, or only shell variables.
        return true;
    };
    let has = |flags: &[&str]| args.iter().any(|arg| flags.contains(&arg.as_str()));
    let operands = || args.iter().filter(|arg| !arg.starts_with('-')).count();
    match name.as_str() {
        name if READING.contains(&name) => true,
        "find" => !args.iter().any(|arg| {
            arg.starts_with("-exec")
                || arg.starts_with("-ok")
                || arg.starts_with("-fprint")
                || arg == "-fls"
                || arg == "-delete"
        }),
        "rg" => !args.iter().any(|arg| arg.starts_with("--pre")),
        "tree" => !has(&["-o"]),
        // `-o` also inside bundled short options such as `-uo`.
        "sort" => !args.iter().any(|arg| {
            arg.starts_with("--output")
                || arg.starts_with('-') && !arg.starts_with("--") && arg.contains('o')
        }),
        "uniq" => operands() <= 1,
        "date" => !args
            .iter()
            .any(|arg| arg.starts_with("-s") || arg.starts_with("--set")),
        "env" | "hostname" => args.is_empty(),
        "command" => args.first().is_some_and(|arg| arg == "-v"),
        "sed" => is_reading_sed(args),
        "git" => {
            args.first()
                .is_some_and(|arg| READING_GIT.contains(&arg.as_str()))
                && !args.iter().any(|arg| arg.starts_with("--output"))
        }
        _ => false,
    }
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Only `sed -n` with print scripts such as `1,5p` or `/text/p` is known to read.
fn is_reading_sed(args: &[String]) -> bool {
    let Some((flag, rest)) = args.split_first() else {
        return false;
    };
    let Some((script, files)) = rest.split_first() else {
        return false;
    };
    let prints = |script: &str| {
        script.split(';').all(|one| {
            one.strip_suffix('p').is_some_and(|address| {
                address
                    .chars()
                    .all(|c| c.is_ascii_digit() || ",$ ".contains(c))
                    || (address.len() > 1 && address.starts_with('/') && address.ends_with('/'))
            })
        })
    };
    flag == "-n" && prints(script) && files.iter().all(|file| !file.starts_with('-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_commands_are_not_work() {
        for command in [
            "ls",
            "ls -la src | head -n 20",
            "cat a.txt; cat b.txt",
            "cd src && grep -rn 'a|b; c > d' .",
            "sed -n 1,40p main.rs",
            "sed -n '/fn main/p' main.rs",
            "find . -name '*.rs' 2>/dev/null | wc -l",
            "git status && git diff --stat",
            "cat a >/dev/null 2>&1 || echo missing",
            "LC_ALL=C sort a.txt &>/dev/null",
            "# look first\nhead -c 100 < a.bin",
        ] {
            assert!(is_reading_only(command), "{command}");
        }
    }

    #[test]
    fn everything_else_is_work() {
        for command in [
            "cargo build",
            "npm test",
            "cat a; ./build.sh",
            "ls && make",
            "cat a | python3 -",
            "ls\n./run.sh",
            "echo hi > out.txt",
            "cat a >> b",
            "ls 2> errors.log",
            "printf x &> all.log",
            "find . -name '*.tmp' -delete",
            "sed -i s/a/b/ f",
            "sed -n 'w out' f",
            "sort -o out in",
            "sort -uo out in",
            "uniq in out",
            "git commit -m x",
            "echo $(./build.sh)",
            "echo \"`make`\"",
            "(cd a && make)",
            "for f in *; do cat \"$f\"; done",
            "echo 'unterminated",
        ] {
            assert!(!is_reading_only(command), "{command}");
        }
    }

    #[test]
    fn only_a_new_successful_command_is_work() {
        assert!(is_work(ExecutionProgress::New, "make"));
        assert!(!is_work(ExecutionProgress::Repeated, "make"));
        assert!(!is_work(ExecutionProgress::NotSuccessful, "make"));
        assert!(!is_work(ExecutionProgress::New, "cat a"));
    }
}
