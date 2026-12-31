//! Command text that a tool hands to a shell (Issue #1630).
//!
//! `sh -c 'cat out/secret'` names its path inside one quoted word, which the
//! checks of the command line read as that word and not as a command. This
//! module lists the tools that hand text to a shell ([`TOOLS`]), takes such
//! texts out of a command, and judges the static paths of each one.
//!
//! It runs after the other checks of the path confinement and only adds
//! refusals. A command that uses no tool of the table is not judged here.
//! Only words without a variable or a substitution are judged; another word is
//! refused only if its fixed part already leaves the workspace.

use std::path::{Component, Path, PathBuf};

use super::super::bash_write_guard::{self, Inspection, ShellForm};
use super::super::{path_guard, shell_lexical};
use super::path_tokens::CrMode;
use super::{BashPathConfinementRejection, read_guard};

/// The deepest text that is read: a text inside a text inside a text inside a
/// text.
const MAX_LEVELS: usize = 4;
/// The most texts read for one command.
const MAX_TEXTS: usize = 64;
/// The most commands followed inside one command (`xargs timeout 5 xargs ...`).
const MAX_COMMAND_DEPTH: usize = 32;
/// The most working-directory candidates carried into a text.
const MAX_FOLDERS: usize = 64;

const OPERATION: &str = "shell text";
const UNREADABLE: &str = "<shell text>";

/// Where a tool takes the text, or the command, that it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reader {
    // Kind 1: the text is always run by a shell.
    Eval,
    Trap,
    Watch,
    // Kind 2: only the value of an option is.
    Shell,
    Fish,
    Su,
    Flock,
    Script,
    Npx,
    Npm,
    // Kind 3: the following words are run as a command.
    Find,
    Xargs,
    Parallel,
    Prefix,
}

/// The tools that hand text to a shell, by kind. This is the one table.
const TOOLS: &[(&str, Reader)] = &[
    ("eval", Reader::Eval),
    ("trap", Reader::Trap),
    ("watch", Reader::Watch),
    ("sh", Reader::Shell),
    ("bash", Reader::Shell),
    ("dash", Reader::Shell),
    ("zsh", Reader::Shell),
    ("ksh", Reader::Shell),
    ("ksh93", Reader::Shell),
    ("mksh", Reader::Shell),
    ("pdksh", Reader::Shell),
    ("ash", Reader::Shell),
    ("rbash", Reader::Shell),
    ("yash", Reader::Shell),
    ("posh", Reader::Shell),
    ("csh", Reader::Shell),
    ("tcsh", Reader::Shell),
    ("fish", Reader::Fish),
    ("su", Reader::Su),
    ("flock", Reader::Flock),
    ("script", Reader::Script),
    ("npx", Reader::Npx),
    ("npm", Reader::Npm),
    ("find", Reader::Find),
    ("gfind", Reader::Find),
    ("xargs", Reader::Xargs),
    ("gxargs", Reader::Xargs),
    ("parallel", Reader::Parallel),
    ("timeout", Reader::Prefix),
    ("gtimeout", Reader::Prefix),
    ("nice", Reader::Prefix),
    ("nohup", Reader::Prefix),
    ("env", Reader::Prefix),
    ("command", Reader::Prefix),
    ("builtin", Reader::Prefix),
    ("exec", Reader::Prefix),
    ("sudo", Reader::Prefix),
    ("doas", Reader::Prefix),
    ("ionice", Reader::Prefix),
    ("stdbuf", Reader::Prefix),
    ("time", Reader::Prefix),
    ("setsid", Reader::Prefix),
    ("caffeinate", Reader::Prefix),
    ("arch", Reader::Prefix),
    ("chrt", Reader::Prefix),
    ("taskset", Reader::Prefix),
    ("strace", Reader::Prefix),
    ("ltrace", Reader::Prefix),
    ("busybox", Reader::Prefix),
];

/// The names in the table of tools, so that a test can cover every entry.
pub fn tool_names() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().map(|(name, _)| *name)
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn reader_of(word: &str) -> Option<Reader> {
    let name = base_name(word);
    TOOLS
        .iter()
        .find(|(tool, _)| *tool == name)
        .map(|(_, reader)| *reader)
}

/// The texts found in one command line. `overflow` is set when a bound stopped
/// the reading, so the command cannot be judged.
#[derive(Default)]
struct Texts {
    found: Vec<String>,
    overflow: bool,
}

impl Texts {
    fn push(&mut self, text: impl Into<String>) {
        if self.found.len() > MAX_TEXTS {
            self.overflow = true;
        } else {
            self.found.push(text.into());
        }
    }

    fn join(&mut self, words: &[String]) {
        if !words.is_empty() {
            self.push(words.join(" "));
        }
    }

    /// Reads one command given as its words, the program first.
    fn command(&mut self, words: &[String], depth: usize) {
        let Some(first) = words.first() else {
            return;
        };
        if depth >= MAX_COMMAND_DEPTH {
            self.overflow = true;
            return;
        }
        match reader_of(first) {
            Some(Reader::Prefix) | None => self.behind_prefixes(words, depth),
            Some(reader) => self.tool(reader, &words[1..], depth),
        }
    }

    fn behind_prefixes(&mut self, words: &[String], depth: usize) {
        let spelled: Vec<&str> = words.iter().map(String::as_str).collect();
        let name = base_name(&words[0]);
        match bash_write_guard::program_after_prefixes(&spelled) {
            Some((program, arguments)) if program != name => {
                let mut inner = vec![program];
                inner.extend(arguments);
                self.command(&inner, depth + 1);
            }
            // A prefix the resolver does not know, or cannot read to the end:
            // every later word that names a tool is read as that tool.
            found => {
                if found.is_none() || reader_of(name) == Some(Reader::Prefix) {
                    self.any_later_tool(&words[1..], depth);
                }
            }
        }
    }

    fn any_later_tool(&mut self, words: &[String], depth: usize) {
        for (index, word) in words.iter().enumerate() {
            if self.overflow {
                return;
            }
            if let Some(reader) = reader_of(word)
                && reader != Reader::Prefix
            {
                self.tool(reader, &words[index + 1..], depth + 1);
            }
        }
    }

    fn tool(&mut self, reader: Reader, arguments: &[String], depth: usize) {
        match reader {
            Reader::Eval => {
                let start = usize::from(arguments.first().is_some_and(|word| word == "--"));
                self.join(&arguments[start..]);
            }
            Reader::Trap => self.trap(arguments),
            Reader::Watch => self.watch(arguments, depth),
            Reader::Shell => {
                if let ShellForm::Command(Some(index)) = bash_write_guard::shell_form(arguments) {
                    self.push(arguments[index].clone());
                }
            }
            Reader::Fish => self.fish(arguments),
            Reader::Su => self.option_values(arguments, "sgGw", &["--session-command"]),
            Reader::Flock => self.flock(arguments, depth),
            Reader::Script => {
                self.option_values(arguments, "EoIOBTtm", &[]);
                // `script FILE command ...`
                if let Some(file) = arguments.iter().position(|word| !word.starts_with('-')) {
                    self.command(&arguments[file + 1..], depth + 1);
                }
            }
            Reader::Npx => self.npx(arguments),
            Reader::Npm => self.npm(arguments),
            Reader::Find => self.find(arguments, depth),
            Reader::Xargs => self.xargs(arguments, depth),
            Reader::Parallel => self.parallel(arguments, depth),
            Reader::Prefix => self.any_later_tool(arguments, depth),
        }
    }

    fn trap(&mut self, arguments: &[String]) {
        let start = usize::from(arguments.first().is_some_and(|word| word == "--"));
        // `trap -p` and `trap -l` print; `trap - SIG` and `trap SIG` reset.
        if let [action, _, ..] = &arguments[start..]
            && !action.starts_with('-')
            && !action.is_empty()
        {
            self.push(action.clone());
        }
    }

    fn watch(&mut self, arguments: &[String], depth: usize) {
        let mut index = 0;
        let mut as_words = false;
        while let Some(word) = arguments.get(index) {
            match word.as_str() {
                "--" => {
                    index += 1;
                    break;
                }
                "-n" | "--interval" | "-q" | "--equexit" => index += 2,
                "-x" | "--exec" => {
                    as_words = true;
                    index += 1;
                }
                word if word.starts_with('-') => index += 1,
                _ => break,
            }
        }
        let rest = arguments.get(index..).unwrap_or_default();
        if as_words {
            self.command(rest, depth + 1);
        } else {
            self.join(rest);
        }
    }

    fn fish(&mut self, arguments: &[String]) {
        if let ShellForm::Command(Some(index)) = bash_write_guard::shell_form(arguments) {
            self.push(arguments[index].clone());
        }
        for (index, word) in arguments.iter().enumerate() {
            if let Some(value) = word
                .strip_prefix("--command=")
                .or_else(|| word.strip_prefix("--init-command="))
            {
                self.push(value);
            } else if matches!(word.as_str(), "--command" | "--init-command" | "-C")
                && let Some(value) = arguments.get(index + 1)
            {
                self.push(value.clone());
            }
        }
    }

    /// The value of the command option at `index`: `-c V`, `-cV`, a cluster
    /// such as `-lc V`, `--command V`, `--command=V`, or `--call`. Every
    /// occurrence is read, so the one the tool uses is among them. `valued` are
    /// the short options whose value takes the rest of a cluster.
    fn option_value(
        &mut self,
        arguments: &[String],
        index: usize,
        valued: &str,
        long: &[&str],
    ) -> bool {
        let word = arguments[index].as_str();
        let attached = if word.starts_with("--") {
            let (name, value) = match word.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (word, None),
            };
            if !matches!(name, "--command" | "--call") && !long.contains(&name) {
                return false;
            }
            value
        } else {
            let Some(cluster) = word.strip_prefix('-') else {
                return false;
            };
            let Some(at) = cluster.find('c') else {
                return false;
            };
            if cluster[..at].chars().any(|ch| valued.contains(ch)) {
                return false;
            }
            Some(&cluster[at + 1..]).filter(|value| !value.is_empty())
        };
        match attached {
            Some(value) => self.push(value),
            None => {
                if let Some(value) = arguments.get(index + 1) {
                    self.push(value.clone());
                }
            }
        }
        true
    }

    fn option_values(&mut self, arguments: &[String], valued: &str, long: &[&str]) {
        for index in 0..arguments.len() {
            if self.overflow {
                return;
            }
            self.option_value(arguments, index, valued, long);
        }
    }

    fn flock(&mut self, arguments: &[String], depth: usize) {
        let mut index = 0;
        let mut has_file = false;
        while let Some(word) = arguments.get(index) {
            if matches!(
                word.as_str(),
                "-w" | "-E" | "--timeout" | "--conflict-exit-code"
            ) {
                index += 2;
            } else if self.option_value(arguments, index, "wE", &[]) || word.starts_with('-') {
                index += 1;
            } else if !has_file {
                has_file = true;
                index += 1;
            } else {
                // The words after the lock file are the command. A command
                // string after `-c` was taken above.
                if !arguments[index - 1].starts_with('-') {
                    self.command(&arguments[index..], depth + 1);
                    return;
                }
                index += 1;
            }
        }
    }

    /// `npx` reads its own options only before the package.
    fn npx(&mut self, arguments: &[String]) {
        const FLAGS: [&str; 9] = [
            "-y",
            "--yes",
            "--no",
            "--no-install",
            "-q",
            "--quiet",
            "--offline",
            "--prefer-offline",
            "--ignore-existing",
        ];
        let mut index = 0;
        let mut may_take_value = false;
        while let Some(word) = arguments.get(index) {
            let word = word.as_str();
            if word == "--" {
                return;
            }
            if self.option_value(arguments, index, "pw", &[]) {
                let separate = word == "--call" || (!word.starts_with("--") && word.ends_with('c'));
                index += if separate { 2 } else { 1 };
                may_take_value = false;
            } else if matches!(
                word,
                "-p" | "--package" | "-w" | "--workspace" | "--cache" | "--registry"
            ) {
                index += 2;
                may_take_value = false;
            } else if word.starts_with('-') {
                may_take_value = !FLAGS.contains(&word) && !word.contains('=');
                index += 1;
            } else if may_take_value {
                // The value of an option that is not listed, or the package:
                // read on, so an option after it is not missed.
                may_take_value = false;
                index += 1;
            } else {
                return;
            }
        }
    }

    fn npm(&mut self, arguments: &[String]) {
        let Some(subcommand) = arguments
            .iter()
            .position(|word| matches!(word.as_str(), "exec" | "x"))
        else {
            return;
        };
        let options = &arguments[subcommand + 1..];
        let end = options
            .iter()
            .position(|word| word == "--")
            .unwrap_or(options.len());
        self.option_values(&options[..end], "pw", &[]);
    }

    fn find(&mut self, arguments: &[String], depth: usize) {
        let mut index = 0;
        while let Some(word) = arguments.get(index) {
            index += 1;
            if !matches!(word.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                continue;
            }
            let start = index;
            while let Some(word) = arguments.get(index) {
                if word == ";" || (word == "+" && index > start && arguments[index - 1] == "{}") {
                    break;
                }
                index += 1;
            }
            self.command(&arguments[start..index], depth + 1);
        }
    }

    fn xargs(&mut self, arguments: &[String], depth: usize) {
        let mut index = 0;
        while let Some(word) = arguments.get(index) {
            let word = word.as_str();
            match word {
                "--" => {
                    index += 1;
                    break;
                }
                "-a" | "-d" | "-E" | "-I" | "-J" | "-L" | "-n" | "-P" | "-R" | "-s" | "-S"
                | "--arg-file" | "--delimiter" | "--max-args" | "--max-procs" | "--max-chars"
                | "--process-slot-var" => index += 2,
                "-0" | "-r" | "-t" | "-p" | "-o" | "-x" | "--null" | "--no-run-if-empty"
                | "--verbose" | "--interactive" | "--open-tty" | "--exit" => index += 1,
                _ if word.starts_with("--") && word.contains('=') => index += 1,
                // A short option with its value attached.
                _ if word.len() > 2
                    && word.starts_with('-')
                    && "adEeIiJLlnPRsS".contains(&word[1..2]) =>
                {
                    index += 1;
                }
                _ if word.starts_with('-') && word.len() > 1 => {
                    self.any_later_tool(&arguments[index + 1..], depth);
                    return;
                }
                _ => break,
            }
        }
        self.command(arguments.get(index..).unwrap_or_default(), depth + 1);
    }

    fn parallel(&mut self, arguments: &[String], depth: usize) {
        let inputs = arguments;
        let end = arguments
            .iter()
            .position(|word| word.starts_with(":::"))
            .unwrap_or(arguments.len());
        let arguments = &arguments[..end];
        let mut index = 0;
        while let Some(word) = arguments.get(index) {
            match word.as_str() {
                "--" => {
                    index += 1;
                    break;
                }
                "-j" | "--jobs" | "-n" | "-N" | "-I" | "-a" | "--arg-file" | "--colsep" => {
                    index += 2;
                }
                word if word.starts_with('-') && word.len() > 1 => {
                    self.any_later_tool(&arguments[index + 1..], depth);
                    index += 1;
                }
                _ => break,
            }
        }
        // `parallel` hands its command to a shell, so one word is a text.
        match arguments.get(index..).unwrap_or_default() {
            [text] => self.push(text.clone()),
            // Without a command, each input is one.
            [] => {
                for input in inputs.iter().skip_while(|word| *word != ":::").skip(1) {
                    if self.overflow {
                        return;
                    }
                    self.push(input.clone());
                }
            }
            words => self.command(words, depth + 1),
        }
    }
}

/// The texts that the commands of `command` hand to a shell; `None` when
/// `command` cannot be read.
fn texts_in(command: &str) -> Option<Texts> {
    let view = shell_lexical::write_guard_view(command)?;
    let mut modes = vec![CrMode::Separator];
    if view.text.contains('\r') {
        modes.push(CrMode::WordChar);
    }
    let mut texts = Texts::default();
    for mode in modes {
        let tokens = bash_write_guard::shell_tokens(&view.text, mode)?;
        for segment in tokens.split(|token| *token == bash_write_guard::ShellToken::SegmentEnd) {
            let words: Vec<String> = bash_write_guard::command_word_tokens(segment)
                .into_iter()
                .map(|word| word.text.clone())
                .collect();
            texts.command(&words, 0);
        }
    }
    Some(texts)
}

/// The folders the relative paths of a text are judged from.
#[derive(Clone)]
struct Folders {
    /// `""` is the workspace root.
    bases: Vec<String>,
    /// A `cd` leads to a folder that cannot be known.
    unknown: bool,
    /// The one folder the text runs in, when a leading `cd` settles it.
    certain: Option<String>,
}

impl Folders {
    fn outer(inspection: &Inspection, command: &str, root: &Path) -> Self {
        Folders {
            certain: certain_folder(command, root, ""),
            bases: inspection.bases.clone(),
            unknown: inspection.glob_destination
                || (inspection.undecidable && inspection.has_working_directory()),
        }
    }

    /// The folders of a text that starts in these ones, and the folders its
    /// own `cd`s name.
    fn inside(
        &self,
        text: &str,
        root: &Path,
        writes: &[(String, String)],
    ) -> (Folders, Vec<String>) {
        let inner = bash_write_guard::inspect_working_directory(text, root);
        let destinations: Vec<&str> = writes
            .iter()
            .filter(|(_, operation)| operation == "working directory")
            .map(|(path, _)| path.as_str())
            .collect();
        let mut unknown = self.unknown
            || (!destinations.is_empty()
                && (inner.undecidable
                    || inner.glob_destination
                    || destinations.iter().any(|path| has_variable(path))));
        let mut bases = self.bases.clone();
        for outer in &self.bases {
            for base in &inner.bases {
                let joined = join(outer, base);
                if bases.len() >= MAX_FOLDERS {
                    unknown = true;
                } else if !bases.contains(&joined) {
                    bases.push(joined);
                }
            }
        }
        let targets = inner
            .targets
            .iter()
            .flat_map(|target| self.bases.iter().map(move |base| join(base, target)))
            .collect();
        let start = self.certain.as_deref();
        let certain = certain_folder(text, root, start.unwrap_or_default()).or_else(|| {
            start
                .filter(|_| destinations.is_empty())
                .map(str::to_string)
        });
        (
            Folders {
                bases,
                unknown,
                certain,
            },
            targets,
        )
    }
}

/// The folder a command surely runs in after it starts in `start`: it begins
/// with `cd <literal folder> &&`, holds no other folder change, and joins its
/// parts only with `&&` and, after that, `|`, so no part can run when the `cd`
/// fails.
fn certain_folder(command: &str, root: &Path, start: &str) -> Option<String> {
    if !joined_only_by_and_or_pipe(command) {
        return None;
    }
    let tokens = bash_write_guard::shell_tokens(command, CrMode::WordChar)?;
    let words: Vec<&str> = tokens
        .iter()
        .filter_map(|token| match token {
            bash_write_guard::ShellToken::Word(word) => Some(word.text.as_str()),
            _ => None,
        })
        .collect();
    let ["cd", folder, ..] = words.as_slice() else {
        return None;
    };
    let changes = words
        .iter()
        .filter(|word| matches!(**word, "cd" | "pushd" | "popd"))
        .count();
    if changes != 1
        || words
            .iter()
            .any(|word| matches!(*word, "eval" | "source" | "."))
        || folder.starts_with('-')
        || folder.contains(['$', '`', '*', '?', '[', '{', '~'])
    {
        return None;
    }
    // A working-directory option (`env -C DIR`) names another folder.
    let inspection = bash_write_guard::inspect_working_directory(command, root);
    if inspection.undecidable
        || inspection.glob_destination
        || inspection
            .bases
            .iter()
            .any(|base| !base.is_empty() && base != folder)
    {
        return None;
    }
    let folder = resolve(root, start, folder)?;
    root.join(&folder).is_dir().then_some(folder)
}

fn joined_only_by_and_or_pipe(command: &str) -> bool {
    let mut quote = None;
    let mut chars = command.chars().peekable();
    let mut previous = ' ';
    // The `cd` itself must be followed by `&&`: in a pipeline it would change
    // the folder of a subshell only.
    let mut after_and = false;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some('"'), '\\') | (None, '\\') => {
                chars.next();
            }
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(ch),
            (None, ';' | '\n' | '(' | ')') => return false,
            (None, '|') if chars.peek() == Some(&'|') || !after_and => return false,
            (None, '&') if chars.peek() == Some(&'&') => {
                chars.next();
                after_and = true;
            }
            (None, '&') if previous != '>' && chars.peek() != Some(&'>') => return false,
            _ => {}
        }
        previous = ch;
    }
    true
}

/// `path` as seen from the workspace folder `folder`, as a workspace-relative
/// spelling; `None` when a step of it leaves the workspace.
fn resolve(root: &Path, folder: &str, path: &str) -> Option<String> {
    let mut at = root.to_path_buf();
    for component in Path::new(folder).join(path).components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(name) => at.push(name),
            Component::ParentDir => {
                at.pop();
            }
            Component::RootDir | Component::Prefix(_) => at = PathBuf::from("/"),
        }
        if let Ok(real) = at.canonicalize() {
            at = real;
        }
        if !at.starts_with(root) {
            return None;
        }
    }
    let relative = at.strip_prefix(root).ok()?.to_str()?;
    Some(if relative.is_empty() {
        ".".to_string()
    } else {
        relative.to_string()
    })
}

fn join(base: &str, path: &str) -> String {
    if base.is_empty() || path.starts_with('/') {
        path.to_string()
    } else if path.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{path}")
    }
}

fn has_variable(word: &str) -> bool {
    word.contains(['$', '`'])
}

struct Judge<'a> {
    root: &'a Path,
    raw_root: &'a Path,
    allowed_read_dirs: &'a [PathBuf],
}

/// The first path of a text that leaves the workspace.
enum Finding {
    Outside(String),
    UnknownFolder(String),
    Unreadable,
}

impl Judge<'_> {
    fn text(&self, text: &str, outer: &Folders) -> Result<Folders, Finding> {
        let read = read_guard::inspect_shell_text(text);
        if read.unverifiable.is_some() {
            return Err(Finding::Unreadable);
        }
        let writes = bash_write_guard::named_write_targets(text);
        let (folders, destinations) = outer.inside(text, self.root, &writes);
        for destination in destinations {
            if !has_variable(&destination) && folders.certain.is_none() {
                self.write_target(&destination)?;
            }
        }
        for (path, operation) in &writes {
            self.write(path, operation, &folders)?;
        }
        // Only a refused entry that is itself a path: a refusal of a name or of
        // a form names no static path.
        if let Some(entry) = &read.search_path_refusal
            && !has_variable(entry)
            && (entry.starts_with('/')
                || entry.starts_with('~')
                || Path::new(entry)
                    .components()
                    .any(|component| component == Component::ParentDir))
        {
            return Err(Finding::Outside(entry.clone()));
        }
        for entry in &read.search_path_entries {
            self.read(entry, false, &folders)?;
        }
        for target in &read.program_writes {
            self.write(target, "program", &folders)?;
        }
        for candidate in &read.candidates {
            self.read(candidate.path(), candidate.expands(), &folders)?;
        }
        for word in &read.dynamic_words {
            self.fixed_part(word, &folders)?;
        }
        let bases = match &folders.certain {
            Some(folder) => std::slice::from_ref(folder),
            None => &folders.bases,
        };
        if let Some(word) =
            read_guard::relative_word_rejection(&read.relative_words, self.root, bases)
        {
            return Err(Finding::Outside(word));
        }
        if folders.unknown
            && let Some(word) = read.operand_words.iter().find(|word| {
                !word.starts_with('/') && !word.starts_with('~') && !has_variable(word)
            })
        {
            return Err(Finding::UnknownFolder(word.clone()));
        }
        Ok(folders)
    }

    fn write_target(&self, path: &str) -> Result<(), Finding> {
        path_guard::ensure_bash_write_target(self.root, path)
            .map_err(|_| Finding::Outside(path.to_string()))
    }

    fn write(&self, path: &str, operation: &str, folders: &Folders) -> Result<(), Finding> {
        if has_variable(path) {
            return self.fixed_part(path, folders);
        }
        if path == "/dev/null" && matches!(operation, "output redirection" | "tee" | "dd") {
            return Ok(());
        }
        if path == "-" && operation == "working directory" {
            return Err(Finding::Outside(path.to_string()));
        }
        if path.starts_with('/') || path.starts_with('~') {
            return self.write_target(path);
        }
        if let Some(folder) = &folders.certain {
            let Some(seen) = resolve(self.root, folder, path) else {
                return Err(Finding::Outside(path.to_string()));
            };
            return self.write_target(&seen);
        }
        self.write_target(path)?;
        if operation == "working directory" {
            return Ok(());
        }
        if folders.unknown {
            return Err(Finding::UnknownFolder(path.to_string()));
        }
        for base in &folders.bases {
            self.write_target(&join(base, path))?;
        }
        Ok(())
    }

    fn read(&self, path: &str, expands: bool, folders: &Folders) -> Result<(), Finding> {
        if has_variable(path) {
            return self.fixed_part(path, folders);
        }
        if !path.starts_with('/')
            && !path.starts_with('~')
            && let Some(folder) = &folders.certain
        {
            return match resolve(self.root, folder, path) {
                Some(seen) if super::ensure_read_candidate(self.root, &seen, expands).is_ok() => {
                    Ok(())
                }
                _ => Err(Finding::Outside(path.to_string())),
            };
        }
        if !super::bash_path_allowed(path, self.root, self.raw_root, expands)
            && !super::allowed_read_candidate(path, expands, self.allowed_read_dirs)
        {
            return Err(Finding::Outside(path.to_string()));
        }
        if path.starts_with('/') {
            return Ok(());
        }
        for base in &folders.bases {
            let joined = join(base, path);
            if super::ensure_read_candidate(self.root, &joined, expands).is_err() {
                return Err(Finding::Outside(joined));
            }
        }
        Ok(())
    }

    /// Judges the part of a word in front of its first variable: only a whole
    /// folder there can show that the word leaves the workspace.
    fn fixed_part(&self, word: &str, folders: &Folders) -> Result<(), Finding> {
        let Some(cut) = word.find(['$', '`']) else {
            return Ok(());
        };
        let mut fixed = &word[..cut];
        if let Some(equals) = fixed.rfind('=') {
            fixed = &fixed[equals + 1..];
        }
        let outside = || Err(Finding::Outside(word.to_string()));
        if fixed.starts_with('~') {
            return outside();
        }
        let Some(slash) = fixed.rfind('/') else {
            return Ok(());
        };
        if fixed.contains("://") {
            return Ok(());
        }
        let folder = &fixed[..=slash];
        if folder.starts_with('/') {
            let inside_the_fixed_part = [self.root, self.raw_root]
                .iter()
                .any(|root| root.to_string_lossy().starts_with(folder));
            let folder = folder.trim_end_matches('/');
            if !inside_the_fixed_part
                && !super::bash_path_allowed(folder, self.root, self.raw_root, false)
            {
                return outside();
            }
            return Ok(());
        }
        let folder = folder.trim_end_matches('/');
        if let Some(certain) = &folders.certain {
            return match resolve(self.root, certain, folder) {
                Some(_) => Ok(()),
                None => outside(),
            };
        }
        for base in &folders.bases {
            let joined = join(base, folder);
            if path_guard::ensure_bash_read_target(self.root, &joined).is_err() {
                return outside();
            }
        }
        Ok(())
    }
}

/// The refusal of the first text of `command` that names a path outside the
/// workspace, that cannot be read, or that passes the bounds.
pub(super) fn rejection(
    command: &str,
    root: &Path,
    raw_root: &Path,
    allowed_read_dirs: &[PathBuf],
    inspection: &Inspection,
) -> Option<BashPathConfinementRejection> {
    let judge = Judge {
        root,
        raw_root,
        allowed_read_dirs,
    };
    // A command line that cannot be read is refused by the checks before this.
    let first = texts_in(command)?;
    let mut overflow = first.overflow;
    let outer = Folders::outer(inspection, command, root);
    let mut pending: std::collections::VecDeque<(String, usize, Folders)> = first
        .found
        .into_iter()
        .map(|text| (text, 1, outer.clone()))
        .collect();
    let mut count = pending.len();
    while let Some((text, level, folders)) = pending.pop_front() {
        if overflow || level > MAX_LEVELS || count > MAX_TEXTS {
            overflow = true;
            break;
        }
        let folders = match judge.text(&text, &folders) {
            Ok(folders) => folders,
            Err(finding) => return Some(refusal(finding, root)),
        };
        let Some(inner) = texts_in(&text) else {
            return Some(refusal(Finding::Unreadable, root));
        };
        overflow |= inner.overflow;
        count += inner.found.len();
        pending.extend(
            inner
                .found
                .into_iter()
                .map(|text| (text, level + 1, folders.clone())),
        );
    }
    overflow.then(|| {
        unread(
            root,
            format!(
                "shell text passes the limit of {MAX_LEVELS} levels or {MAX_TEXTS} texts for one command, so it cannot be proven to remain in the workspace"
            ),
        )
    })
}

fn refusal(finding: Finding, root: &Path) -> BashPathConfinementRejection {
    let (path, why) = match finding {
        Finding::Outside(path) => (path, "leaves"),
        Finding::UnknownFolder(path) => (
            path,
            "follows a working directory change that cannot be determined and may leave",
        ),
        Finding::Unreadable => {
            return unread(
                root,
                "shell text cannot be read (for example an unterminated quote), so it cannot be proven to remain in the workspace".to_string(),
            );
        }
    };
    let mut rejection = super::path_reference_rejection(&path, root, None);
    rejection.operation = OPERATION.to_string();
    rejection.reason = format!(
        "shell text names the path `{path}`, which {why} current workspace root `{}`",
        rejection.root
    );
    rejection.message = format!(
        "bash_path_confinement_error: {}; use workspace-relative path `{}`; {}",
        rejection.reason, rejection.nearest_relative, rejection.guidance
    );
    rejection
}

fn unread(root: &Path, reason: String) -> BashPathConfinementRejection {
    let mut rejection = super::path_reference_rejection(UNREADABLE, root, None);
    rejection.operation = OPERATION.to_string();
    rejection.message = format!("bash_path_confinement_error: {reason}");
    rejection.reason = reason;
    rejection
}
