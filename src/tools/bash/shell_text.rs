//! Command text that a tool hands to a shell (Issue #1630).
//!
//! In `sh -c '...'` the quoted word is a command of its own. This module
//! lists the tools that hand text to a shell ([`TOOLS`]), takes such
//! texts out of a command, and judges the static paths of each one.
//!
//! It runs after the other checks of the path confinement and only adds
//! refusals. A command that uses no tool of the table is not judged here.
//! Only words without a variable or a substitution are judged; another word is
//! refused only if its fixed part already leaves the workspace.
//!
//! Where a variable, a default value, or a substitution stands before or in
//! place of a tool's name, [`runtime_word`] reads that one command further
//! (Issue #1667).

use std::path::{Component, Path, PathBuf};

use super::super::bash_write_guard::{self, Inspection, ShellForm};
use super::super::{path_guard, shell_lexical};
use super::path_tokens::{self, CrMode};
use super::{BashPathConfinementRejection, read_guard};

mod runtime_word;

/// The deepest text that is read: a text inside a text inside a text inside a
/// text.
const MAX_LEVELS: usize = 4;
/// The most texts read for one command.
const MAX_TEXTS: usize = 64;
/// The most texts and substitutions that [`nested_texts`] gives. It is above
/// [`MAX_TEXTS`] because an ordinary script holds many substitutions.
pub(crate) const MAX_NESTED_TEXTS: usize = 1024;
/// The most tool readings of one command, its texts included.
const MAX_READINGS: usize = 1024;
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
    /// `csh` and `tcsh`, which attach a name to `-D`.
    CShell,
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

/// The options of one tool. A short option is a letter; a long one is matched
/// only when spelled in full.
struct Options {
    flags: &'static str,
    valued: &'static str,
    /// Some systems take the next word as the value of the bare letter and
    /// others do not.
    differs: &'static str,
    /// A word that starts with `-` can be the value of an option.
    takes_dash: bool,
    /// The value, if any, is attached to the letter.
    attached: &'static str,
    /// The value is a text.
    command: &'static str,
    long_flags: &'static [&'static str],
    long_valued: &'static [&'static str],
    long_command: &'static [&'static str],
}

const SU: Options = Options {
    flags: "lmpfPThV",
    valued: "sgGw",
    differs: "",
    takes_dash: true,
    attached: "",
    command: "c",
    long_flags: &[
        "login",
        "preserve-environment",
        "fast",
        "pty",
        "no-pty",
        "help",
        "version",
    ],
    long_valued: &["shell", "group", "supp-group", "whitelist-environment"],
    long_command: &["command", "session-command"],
};

const FLOCK: Options = Options {
    flags: "sxenuoFhV",
    valued: "wE",
    differs: "",
    takes_dash: true,
    attached: "",
    command: "c",
    long_flags: &[
        "shared",
        "exclusive",
        "nonblock",
        "nb",
        "unlock",
        "close",
        "no-fork",
        "verbose",
        "fcntl",
        "help",
        "version",
    ],
    long_valued: &["wait", "timeout", "conflict-exit-code"],
    long_command: &["command"],
};

const SCRIPT: Options = Options {
    flags: "aefFqdkprhV",
    valued: "EoIOBTm",
    differs: "t",
    takes_dash: true,
    attached: "t",
    command: "c",
    long_flags: &[
        "append", "return", "flush", "quiet", "force", "timing", "help", "version",
    ],
    long_valued: &[
        "echo",
        "log-in",
        "log-out",
        "log-io",
        "log-timing",
        "output-limit",
        "logging-format",
    ],
    long_command: &["command"],
};

/// The settings of `npm exec`, which `npx` takes too.
const NPM_LONG_FLAGS: &[&str] = &[
    "yes",
    "no",
    "no-install",
    "offline",
    "prefer-offline",
    "prefer-online",
    "ignore-existing",
    "quiet",
    "silent",
    "verbose",
    "workspaces",
    "include-workspace-root",
    "global",
    "force",
    "legacy-peer-deps",
    "strict-peer-deps",
    "ignore-scripts",
    "foreground-scripts",
    "audit",
    "no-audit",
    "fund",
    "no-fund",
    "save",
    "no-save",
    "package-lock",
    "no-package-lock",
    "no-update-notifier",
    "no-color",
    "json",
    "parseable",
    "help",
    "version",
];
/// The settings of `npm exec` that take a value, and those of `npx` only.
macro_rules! npm_valued {
    ($($only:literal),*) => {
        &[
            "package",
            "workspace",
            "cache",
            "registry",
            "userconfig",
            "globalconfig",
            "prefix",
            "loglevel",
            "location",
            "script-shell",
            "shell",
            "node-options",
            "npm",
            "tag",
            "omit",
            "include",
            "before",
            "install-strategy",
            "logs-dir",
            "logs-max",
            $($only,)*
        ]
    };
}

/// `-p` is a package and `-n` a `node` argument for `npx` only.
const NPX: Options = Options {
    flags: "yqhHvdsgfalSBDEOP?",
    valued: "pnwCLm",
    differs: "",
    takes_dash: false,
    attached: "",
    command: "c",
    long_flags: NPM_LONG_FLAGS,
    long_valued: npm_valued!("node-arg"),
    long_command: &["call"],
};

const NPM: Options = Options {
    flags: "yqhHvdsgfalSBDEOP?pn",
    valued: "wCLm",
    differs: "",
    takes_dash: false,
    attached: "",
    command: "c",
    long_flags: NPM_LONG_FLAGS,
    long_valued: npm_valued!(),
    long_command: &["call"],
};

const FISH: Options = Options {
    flags: "ilnNPvh",
    valued: "dofp",
    differs: "",
    takes_dash: true,
    attached: "",
    command: "cC",
    long_flags: &[
        "interactive",
        "login",
        "no-config",
        "no-execute",
        "private",
        "help",
        "version",
    ],
    long_valued: &[
        "debug",
        "debug-output",
        "features",
        "profile",
        "profile-startup",
    ],
    long_command: &["command", "init-command"],
};

const WATCH: Options = Options {
    flags: "gtbecCfwprhvx",
    valued: "nqs",
    differs: "",
    takes_dash: true,
    attached: "d",
    command: "",
    long_flags: &[
        "differences",
        "chgexit",
        "errexit",
        "no-title",
        "beep",
        "color",
        "no-color",
        "precise",
        "exec",
        "no-wrap",
        "no-linewrap",
        "no-rerun",
        "follow",
        "help",
        "version",
    ],
    long_valued: &["interval", "equexit", "shotsdir"],
    long_command: &[],
};

const XARGS: Options = Options {
    flags: "0rtpox",
    valued: "adEIJLnPRsS",
    differs: "",
    takes_dash: true,
    attached: "eil",
    command: "",
    long_flags: &[
        "null",
        "no-run-if-empty",
        "verbose",
        "interactive",
        "open-tty",
        "exit",
        "show-limits",
        "eof",
        "replace",
        "max-lines",
        "help",
        "version",
    ],
    long_valued: &[
        "arg-file",
        "delimiter",
        "max-args",
        "max-procs",
        "max-chars",
        "process-slot-var",
    ],
    long_command: &[],
};

const PARALLEL: Options = Options {
    flags: "kumXqr0gtvpxhV",
    valued: "jPnNIaCdLEJsD",
    differs: "",
    takes_dash: true,
    attached: "eil",
    command: "",
    long_flags: &[
        "keep-order",
        "keeporder",
        "group",
        "ungroup",
        "line-buffer",
        "lb",
        "tag",
        "dry-run",
        "bar",
        "eta",
        "progress",
        "no-notice",
        "will-cite",
        "null",
        "verbose",
        "silent",
        "quote",
        "pipe",
        "pipepart",
        "link",
        "resume",
        "resume-failed",
        "retry-failed",
        "shuf",
        "compress",
        "cleanup",
        "transfer",
        "tmux",
        "fifo",
        "cat",
        "onall",
        "nonall",
        "no-run-if-empty",
        "semaphore",
        "help",
        "version",
    ],
    long_valued: &[
        "jobs",
        "max-procs",
        "max-args",
        "max-chars",
        "arg-file",
        "colsep",
        "delimiter",
        "halt",
        "joblog",
        "results",
        "res",
        "tagstring",
        "delay",
        "timeout",
        "retries",
        "sshloginfile",
        "sshdelay",
        "workdir",
        "wd",
        "env",
        "nice",
        "load",
        "memfree",
        "block",
        "header",
        "tmpdir",
        "return",
        "trc",
        "basefile",
        "bf",
        "recend",
        "recstart",
    ],
    long_command: &[],
};

/// The long options of the shells; `--rcfile` and `--init-file` take a value.
const SHELL_LONG_OPTIONS: [&str; 15] = [
    "login",
    "norc",
    "noprofile",
    "posix",
    "rcfile",
    "init-file",
    "noediting",
    "restricted",
    "verbose",
    "version",
    "help",
    "debugger",
    "dump-strings",
    "dump-po-strings",
    "pretty-print",
];

/// How one option word was read.
enum OptionWord {
    /// The word is an operand.
    Operand,
    /// An option; reading goes on at this index.
    Next(usize),
    /// An option that is not listed: every later word has been read.
    Unknown,
}

/// Whether a word can be more than one plain word when a shell reads it again.
fn reads_as_shell_text(word: &str) -> bool {
    word.contains(|ch: char| ch.is_whitespace() || ";|&<>()$`'\"\\".contains(ch))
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
    ("csh", Reader::CShell),
    ("tcsh", Reader::CShell),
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

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let name = name.strip_suffix('+').unwrap_or(name);
        !name.is_empty()
            && !name.starts_with(|ch: char| ch.is_ascii_digit())
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

/// The spellings `npm` reads as `exec`.
fn is_npm_exec(word: &str) -> bool {
    matches!(word, "exec" | "exe" | "x")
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
    /// Tool readings so far, those of the earlier texts included.
    readings: usize,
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
        if self.overflow || depth >= MAX_COMMAND_DEPTH {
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
        let found = bash_write_guard::program_after_prefixes(&spelled);
        if let Some((program, arguments)) = &found {
            // Assignments that stand behind a prefix are not the program.
            let start = words.len().saturating_sub(arguments.len() + 1);
            let assignments = words[start..]
                .iter()
                .take_while(|word| is_assignment(word))
                .count();
            if assignments > 0 {
                self.command(&words[start + assignments..], depth + 1);
                return;
            }
            if program != name {
                let mut inner = vec![program.clone()];
                inner.extend(arguments.iter().cloned());
                self.command(&inner, depth + 1);
                return;
            }
        }
        // A prefix the resolver does not know, or cannot read to the end: every
        // later word that names a tool is read as that tool.
        if found.is_none() || reader_of(name) == Some(Reader::Prefix) {
            self.any_later_tool(&words[1..], depth);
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
        self.readings += 1;
        if self.overflow || self.readings > MAX_READINGS || depth >= MAX_COMMAND_DEPTH {
            self.overflow = true;
            return;
        }
        match reader {
            Reader::Eval => {
                let start = usize::from(arguments.first().is_some_and(|word| word == "--"));
                self.join(&arguments[start..]);
            }
            Reader::Trap => self.trap(arguments, depth),
            Reader::Watch => self.watch(arguments, depth),
            Reader::Shell => self.shell(arguments, depth),
            Reader::CShell => {
                // A name attached to `-D` holds no other option.
                let words: Vec<String> = arguments
                    .iter()
                    .filter(|word| !(word.starts_with("-D") && word.len() > 2))
                    .cloned()
                    .collect();
                self.shell(&words, depth);
            }
            Reader::Fish => {
                self.scan(&FISH, arguments, depth);
            }
            Reader::Su => {
                self.scan(&SU, arguments, depth);
            }
            Reader::Flock => self.flock(&FLOCK, arguments, depth),
            // `script FILE command ...`: the words after the file are one.
            Reader::Script => self.flock(&SCRIPT, arguments, depth),
            Reader::Npx => {
                if let Some(start) = self.leading_options(&NPX, arguments, depth) {
                    self.run_words(arguments.get(start..).unwrap_or_default(), depth);
                }
            }
            Reader::Npm => self.npm(arguments, depth),
            Reader::Find => self.find(arguments, depth),
            Reader::Xargs => self.xargs(arguments, depth),
            Reader::Parallel => self.parallel(arguments, depth),
            Reader::Prefix => self.any_later_tool(arguments, depth),
        }
    }

    /// Reads every word as a text and as the start of a command, for a tool
    /// whose words cannot be told apart.
    fn every_word(&mut self, words: &[String], depth: usize) {
        for word in words {
            if self.overflow {
                return;
            }
            let value = match word.strip_prefix('-') {
                Some(option) => match option.split_once('=') {
                    Some((_, value)) => value,
                    None => {
                        let mut rest = option.chars();
                        rest.next();
                        rest.as_str()
                    }
                },
                None => word,
            };
            if reads_as_shell_text(value) {
                self.push(value);
            }
        }
        self.any_later_tool(words, depth);
    }

    /// Reads the word at `index` as an option of the tool.
    fn option(
        &mut self,
        options: &Options,
        arguments: &[String],
        index: usize,
        depth: usize,
    ) -> OptionWord {
        let word = arguments[index].as_str();
        let next = arguments.get(index + 1);
        let dash_next = !options.takes_dash && next.is_some_and(|next| next.starts_with('-'));
        if let Some(long) = word.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            let taken = index + 1 + usize::from(value.is_none());
            if options.long_command.contains(&name) {
                if let Some(text) = value.or(next.map(String::as_str)) {
                    self.push(text);
                }
                return OptionWord::Next(taken);
            }
            if options.long_valued.contains(&name) {
                if !(dash_next && value.is_none()) {
                    return OptionWord::Next(taken);
                }
            } else if name.is_empty() || options.long_flags.contains(&name) {
                return OptionWord::Next(index + 1);
            }
        } else {
            let Some(cluster) = word.strip_prefix('-') else {
                return OptionWord::Operand;
            };
            let mut letters = cluster.chars();
            loop {
                let Some(letter) = letters.next() else {
                    return OptionWord::Next(index + 1);
                };
                let rest = letters.as_str();
                let taken = index + 1 + usize::from(rest.is_empty());
                if options.command.contains(letter) {
                    let text = Some(rest)
                        .filter(|rest| !rest.is_empty())
                        .or(next.map(String::as_str));
                    if let Some(text) = text {
                        self.push(text);
                    }
                    return OptionWord::Next(taken);
                }
                if options.valued.contains(letter) {
                    if dash_next && rest.is_empty() {
                        break;
                    }
                    return OptionWord::Next(taken);
                }
                if rest.is_empty() && options.differs.contains(letter) {
                    break;
                }
                if options.attached.contains(letter) {
                    return OptionWord::Next(index + 1);
                }
                if !options.flags.contains(letter) {
                    break;
                }
            }
        }
        self.every_word(&arguments[index..], depth);
        OptionWord::Unknown
    }

    /// Reads the options of a tool wherever they stand, and gives the indexes
    /// of the operands.
    fn scan(&mut self, options: &Options, arguments: &[String], depth: usize) -> Vec<usize> {
        let mut operands = Vec::new();
        let mut index = 0;
        while index < arguments.len() && !self.overflow {
            index = match self.option(options, arguments, index, depth) {
                OptionWord::Operand => {
                    operands.push(index);
                    index + 1
                }
                OptionWord::Next(next) => next,
                OptionWord::Unknown => break,
            };
        }
        operands
    }

    /// Reads the options in front of the first operand, and gives its index, or
    /// the number of words without one. `None` after an option that is not
    /// listed.
    fn leading_options(
        &mut self,
        options: &Options,
        arguments: &[String],
        depth: usize,
    ) -> Option<usize> {
        let mut index = 0;
        while index < arguments.len() && !self.overflow {
            if arguments[index] == "--" {
                return Some(index + 1);
            }
            index = match self.option(options, arguments, index, depth) {
                OptionWord::Operand => return Some(index),
                OptionWord::Next(next) => next,
                OptionWord::Unknown => return None,
            };
        }
        Some(arguments.len())
    }

    fn shell(&mut self, arguments: &[String], depth: usize) {
        let mut index = 0;
        while let Some(word) = arguments.get(index) {
            index += 1;
            if let Some(long) = word.strip_prefix("--") {
                if long.is_empty() {
                    break;
                }
                if !SHELL_LONG_OPTIONS.contains(&long) {
                    self.every_word(&arguments[index - 1..], depth);
                    break;
                }
                index += usize::from(matches!(long, "rcfile" | "init-file"));
            } else if matches!(word.as_str(), "-R" | "-T") {
                // These take a value in some shells only.
                self.every_word(&arguments[index - 1..], depth);
                break;
            } else if word.len() > 1 && word.starts_with(['-', '+']) {
                index += word.chars().filter(|ch| matches!(ch, 'o' | 'O')).count();
            } else {
                break;
            }
        }
        if let ShellForm::Command(Some(index)) = bash_write_guard::shell_form(arguments) {
            self.push(arguments[index].clone());
        }
    }

    fn trap(&mut self, arguments: &[String], depth: usize) {
        let start = usize::from(arguments.first().is_some_and(|word| word == "--"));
        let Some(action) = arguments.get(start) else {
            return;
        };
        // `trap -p` and `trap -l` print; `trap - SIG` and `trap SIG` reset.
        if action.starts_with('-') && action.len() > 1 && start == 0 {
            if !action[1..].chars().all(|ch| matches!(ch, 'l' | 'p')) {
                self.every_word(arguments, depth);
            }
        } else if arguments.len() > start + 1 && action != "-" && !action.is_empty() {
            self.push(action.clone());
        }
    }

    fn watch(&mut self, arguments: &[String], depth: usize) {
        let Some(start) = self.leading_options(&WATCH, arguments, depth) else {
            return;
        };
        let as_words = arguments[..start].iter().any(|word| {
            word == "--exec"
                || (word.starts_with('-') && !word.starts_with("--") && word.contains('x'))
        });
        let rest = arguments.get(start..).unwrap_or_default();
        if as_words {
            self.command(rest, depth + 1);
        } else {
            self.join(rest);
        }
    }

    /// `flock` and `script`: options, one file, then a command.
    fn flock(&mut self, options: &Options, arguments: &[String], depth: usize) {
        let mut index = 0;
        let mut has_file = false;
        while index < arguments.len() && !self.overflow {
            index = match self.option(options, arguments, index, depth) {
                OptionWord::Operand if has_file => {
                    self.command(&arguments[index..], depth + 1);
                    return;
                }
                OptionWord::Operand => {
                    has_file = true;
                    index + 1
                }
                OptionWord::Next(next) => next,
                OptionWord::Unknown => return,
            };
        }
    }

    /// `npm` is `npm exec` when its first operand is `exec` or `x`. It reads
    /// its options on both sides of it, up to `--`.
    fn npm(&mut self, arguments: &[String], depth: usize) {
        if !arguments.iter().any(|word| is_npm_exec(word)) {
            return;
        }
        let end = arguments
            .iter()
            .position(|word| word == "--")
            .unwrap_or(arguments.len());
        // Read apart, so that another subcommand adds nothing.
        let mut read = Texts {
            readings: self.readings,
            ..Texts::default()
        };
        let operands = read.scan(&NPM, &arguments[..end], depth);
        // Such a word behind a flag can be the value of the flag.
        let is_flag_value = |index: usize| {
            matches!(
                arguments[index].as_str(),
                "true" | "false" | "null" | "always"
            ) && index > 0
                && arguments[index - 1].starts_with('-')
        };
        let mut words = operands.iter().copied().filter(|i| !is_flag_value(*i));
        if words.next().is_some_and(|i| !is_npm_exec(&arguments[i])) {
            self.readings = read.readings;
            return;
        }
        self.readings = read.readings;
        self.overflow |= read.overflow;
        for text in read.found {
            self.push(text);
        }
        // The words that run: after `--`, or from the operand behind `exec`,
        // read with and without a value of a flag in front.
        let behind = operands
            .iter()
            .copied()
            .skip_while(|i| !is_npm_exec(&arguments[*i]))
            .skip(1);
        let first = behind.clone().next();
        let second = behind.clone().find(|i| !is_flag_value(*i));
        let start = first.unwrap_or(end + 1);
        self.run_words(arguments.get(start..).unwrap_or_default(), depth);
        if second != first {
            let start = second.unwrap_or(end + 1);
            self.run_words(arguments.get(start..).unwrap_or_default(), depth);
        }
    }

    /// The words that `npx` and `npm exec` run. The first one reaches a shell
    /// as it is written.
    fn run_words(&mut self, words: &[String], depth: usize) {
        if let Some(first) = words.first()
            && reads_as_shell_text(first)
        {
            self.push(first.clone());
        }
        self.command(words, depth + 1);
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
        if let Some(start) = self.leading_options(&XARGS, arguments, depth) {
            self.command(arguments.get(start..).unwrap_or_default(), depth + 1);
        }
    }

    /// `parallel` joins its command words and hands them to a shell.
    fn parallel(&mut self, arguments: &[String], depth: usize) {
        let end = arguments
            .iter()
            .position(|word| word.starts_with(":::"))
            .unwrap_or(arguments.len());
        let Some(start) = self.leading_options(&PARALLEL, &arguments[..end], depth) else {
            // An option that is not listed: the inputs are read as well.
            self.every_word(&arguments[end..], depth);
            return;
        };
        let words = arguments[..end].get(start..).unwrap_or_default();
        if words.len() > 1 {
            self.command(words, depth + 1);
        }
        self.join(words);
        // An input is a text when nothing else is, when it stands for the
        // program, or when the command holds a tool that reads texts.
        let joined = words.join(" ");
        let placeholder = arguments[..start].iter().enumerate().any(|(index, word)| {
            let value = match word.strip_prefix("-I") {
                Some("") => arguments.get(index + 1).map(String::as_str),
                value => value,
            };
            value.is_some_and(|value| !value.is_empty() && joined.starts_with(value))
        });
        if words.is_empty() || joined.starts_with('{') || placeholder || holds_tool(&joined) {
            self.inputs(&arguments[end..]);
        }
    }

    /// A plain word as a text holds nothing that the command line's own checks
    /// do not judge, so only the other inputs are read.
    fn inputs(&mut self, inputs: &[String]) {
        for input in inputs.iter().filter(|word| reads_as_shell_text(word)) {
            if self.overflow {
                return;
            }
            self.push(input.clone());
        }
    }
}

/// Whether a command names a tool of the table, a prefix aside.
fn holds_tool(command: &str) -> bool {
    command
        .split(|ch: char| ch.is_whitespace() || ";|&()<>'\"`{}".contains(ch))
        .any(|word| reader_of(word).is_some_and(|reader| reader != Reader::Prefix))
}

/// The texts that the commands of `command` hand to a shell; `None` when
/// `command` cannot be read.
fn texts_in(command: &str, readings: usize) -> Option<Texts> {
    let view = shell_lexical::write_guard_view(command)?;
    let mut modes = vec![CrMode::Separator];
    if view.text.contains('\r') {
        modes.push(CrMode::WordChar);
    }
    let mut texts = Texts {
        readings,
        ..Texts::default()
    };
    for mode in modes {
        let tokens = bash_write_guard::shell_tokens_keeping_backslashes(&view.text, mode)?;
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

/// Every text that `command` hands to a shell, the texts inside them included.
/// `more` adds further texts of one text to read the same way. The second value
/// is false when a text could not be read or a bound stopped the reading.
pub(crate) fn nested_texts(
    command: &str,
    more: impl Fn(&str) -> Vec<String>,
) -> (Vec<String>, bool) {
    let mut found: Vec<String> = Vec::new();
    let mut complete = true;
    let mut readings = 0;
    let mut pending = std::collections::VecDeque::from([(command.to_string(), 0)]);
    while let Some((text, level)) = pending.pop_front() {
        let mut inner = more(&text);
        match texts_in(&text, readings) {
            Some(texts) => {
                readings = texts.readings;
                complete &= !texts.overflow;
                inner.extend(texts.found);
            }
            None => complete = false,
        }
        for next in inner {
            if level >= MAX_LEVELS || found.len() >= MAX_NESTED_TEXTS {
                complete = false;
                break;
            }
            found.push(next.clone());
            pending.push_back((next, level + 1));
        }
    }
    (found, complete)
}

/// The folders the relative paths of a text are judged from.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Folders {
    /// `""` is the workspace root.
    bases: Vec<String>,
    /// A `cd` leads to a folder that cannot be known.
    unknown: bool,
    /// `CDPATH` is set by a command line around the text.
    search_folder_set: bool,
    /// The one folder the text runs in, when a leading `cd` settles it.
    certain: Option<String>,
}

impl Folders {
    fn outer(inspection: &Inspection, command: &str, root: &Path) -> Self {
        let search_folder_set = sets_search_folder(command);
        Folders {
            search_folder_set,
            certain: certain_folder(command, root, "").filter(|_| !search_folder_set),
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
            || (self.search_folder_set && destinations.iter().any(|path| !path.starts_with('/')))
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
        let search_folder_set = self.search_folder_set || sets_search_folder(text);
        let start = self.certain.as_deref();
        let certain = certain_folder(text, root, start.unwrap_or_default())
            .filter(|_| !search_folder_set)
            .or_else(|| {
                start
                    .filter(|_| destinations.is_empty())
                    .map(str::to_string)
            });
        (
            Folders {
                bases,
                unknown,
                search_folder_set,
                certain,
            },
            targets,
        )
    }
}

/// Whether a command line gives `CDPATH` a value or binds it. A line that only
/// names the variable does not.
fn sets_search_folder(command: &str) -> bool {
    let tokens = shell_lexical::write_guard_view(command).and_then(|view| {
        bash_write_guard::shell_tokens_keeping_backslashes(&view.text, CrMode::WordChar)
    });
    let Some(tokens) = tokens else {
        return false;
    };
    tokens
        .split(|token| *token == bash_write_guard::ShellToken::SegmentEnd)
        .any(|segment| {
            let words: Vec<&str> = segment
                .iter()
                .filter_map(|token| match token {
                    bash_write_guard::ShellToken::Word(word) => Some(word.text.as_str()),
                    _ => None,
                })
                .collect();
            segment_sets_search_folder(&words)
        })
}

fn segment_sets_search_folder(mut words: &[&str]) -> bool {
    let assigns = |word: &&str| {
        word.strip_prefix("CDPATH=")
            .or_else(|| word.strip_prefix("CDPATH+="))
            .is_some_and(|value| !value.is_empty())
    };
    while !words.is_empty() {
        // Without a resolved program, no word is known to be data.
        let Some((_, arguments)) = bash_write_guard::program_after_prefixes(words) else {
            return words.iter().any(assigns);
        };
        let start = words.len().saturating_sub(arguments.len() + 1);
        if words[..start].iter().any(assigns) {
            return true;
        }
        let program = words[start];
        let rest = &words[start + 1..];
        if assigns(&program) {
            return true;
        }
        if program.contains('=') {
            words = rest;
            continue;
        }
        return match base_name(program) {
            "export" | "declare" | "typeset" | "readonly" | "local" => rest.iter().any(assigns),
            "read" | "mapfile" | "readarray" | "getopts" | "for" => rest.contains(&"CDPATH"),
            // `printf` binds a name only with `-v`.
            "printf" => rest.starts_with(&["-v", "CDPATH"]),
            _ => false,
        };
    }
    false
}

/// The folder a command surely runs in after it starts in `start`: it begins
/// with `cd <literal folder> &&`, holds no other folder change, and joins its
/// parts only with `&&` and, after that, `|`, so no part can run when the `cd`
/// fails. A `$( )` behind the `cd` is stepped over.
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
    let all: Vec<char> = command.chars().collect();
    let mut quote = None;
    let mut chars = all.iter().copied().enumerate().peekable();
    let mut previous = ' ';
    // The `cd` itself must be followed by `&&`: in a pipeline it would change
    // the folder of a subshell only.
    let mut after_and = false;
    while let Some((index, ch)) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some('"'), '\\') | (None, '\\') => {
                chars.next();
            }
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(ch),
            // A command substitution behind the `cd` runs in a subshell, so
            // what it holds does not join or move the outer parts.
            (None, '$') if after_and && all.get(index + 1) == Some(&'(') => {
                let Some(end) = bash_write_guard::expansion_end(&all, index) else {
                    return false;
                };
                while chars.next_if(|(next, _)| *next < end).is_some() {}
                previous = ')';
                continue;
            }
            (None, ';' | '\n' | '(' | ')') => return false,
            (None, '|') if chars.peek().is_some_and(|c| c.1 == '|') || !after_and => return false,
            (None, '&') if chars.peek().is_some_and(|c| c.1 == '&') => {
                chars.next();
                after_and = true;
            }
            (None, '&') if previous != '>' && chars.peek().is_none_or(|c| c.1 != '>') => {
                return false;
            }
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
        let Some(writes) = bash_write_guard::named_write_targets(text) else {
            return Err(Finding::Unreadable);
        };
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
/// workspace, that cannot be read, or that passes the bounds. The texts of
/// commands with a run-time first word are read last, so that the reasons of
/// the refusals by name stay.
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
    let outer = Folders::outer(inspection, command, root);
    let mut judged = Judged::new();
    named_rejection(command, &judge, &outer, &mut judged)
        .or_else(|| runtime_word::rejection(command, &judge, outer, &judged))
}

/// The texts judged as they stand, by the folders they were judged from, each
/// with the folders for the texts inside it.
type Judged = std::collections::HashMap<(String, Folders), Folders>;

/// The refusal by the texts of the tools that `command` names.
fn named_rejection(
    command: &str,
    judge: &Judge<'_>,
    outer: &Folders,
    judged: &mut Judged,
) -> Option<BashPathConfinementRejection> {
    let root = judge.root;
    // A command line that cannot be read is refused by the checks before this.
    let first = texts_in(command, 0)?;
    let mut readings = first.readings;
    let mut overflow = first.overflow;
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
        let inside = match judge.text(&text, &folders) {
            Ok(folders) => folders,
            Err(finding) => return Some(refusal(finding, root)),
        };
        judged.insert((text.clone(), folders), inside.clone());
        let folders = inside;
        let Some(inner) = texts_in(&text, readings) else {
            return Some(refusal(Finding::Unreadable, root));
        };
        readings = inner.readings;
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
                "shell text passes the limit of {MAX_LEVELS} levels, {MAX_TEXTS} texts, or {MAX_READINGS} tool readings for one command, so it cannot be proven to remain in the workspace"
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
                "shell text cannot be read (for example an unterminated quote, ANSI-C quoting, or `env -S`), so it cannot be proven to remain in the workspace".to_string(),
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
