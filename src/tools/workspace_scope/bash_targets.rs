//! Compares the words of a readable container Bash command with the protected
//! places, in every folder the command can run in.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use super::bash_decision::ContainerBashRefusal;
use super::bash_grammar::{
    Folder, Invocation, Script, Simple, Walk, Word, base_name, expand_home, invocation,
};
use super::bash_xargs::unlexed_words;
use super::{RecordSnapshot, paths, patterns, proc};

/// What a program does with one of its words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Reads, changes, or an unknown use.
    Use,
    /// Shows the name only.
    Name,
    /// Shows names down to a depth; `None` has no limit.
    Depth(Option<usize>),
    /// Takes new files.
    Destination,
    /// Takes an unpacked archive or the contents of a folder.
    Extraction,
}

/// Why the comparison ends early.
enum Stop {
    Refused(ContainerBashRefusal),
    NotReadable,
}

type Checked = Result<(), Stop>;

/// Programs that only print their operands, so any of them can be quoted text.
const TEXT_PRINTERS: &[&str] = &["echo", "printf"];

/// The tests of `find` that are read, with a value and without.
const FIND_VALUED: &str = "-name -iname -path -ipath -type -maxdepth -mindepth -size -mtime -mmin -user -group -perm -printf";
const FIND_PLAIN: &str =
    "! -not -o -or -a -and ( ) , -empty -xdev -mount -prune -print -print0 -ls";

/// The options that are read where words have roles of their own: letters without
/// a value, letters with a value that stand alone, letters with a value that can
/// end a bundle or take a joined number, and long words. `_` is none.
const KNOWN_OPTIONS: &str = "\
cp rRapfvnuLPdi t _ --target-directory=
mv fvn t _ --target-directory=
install Dv t m --target-directory=
tar,gtar,bsdtar xctzjJvpO C f --strip-components= --exclude= --directory=
unzip qol d _
sed,gsed nirE ef _ --expression=
awk,gawk,mawk,nawk _ Fvf _
jq rcsne f _
grep,egrep,fgrep rRnilLEFPvwxcoqshH0123456789 _ efmABC --include= --exclude= --exclude-dir= --color= --regexp=
make,gmake jksBn0123456789 C f --directory=
ninja j0123456789 C _
git aAbdDfnruvqspix0123456789 C m --cached --oneline --stat --name-only --name-status --depth --depth= --branch --hard --soft --rebase --global --add --all --amend --tags --force --no-pager --grep --grep=
ls laAh1trSdR _ _
du shkmca _ d --max-depth=
sort unrhV _ kt --field-separator=
wc lcw _ _
xz,unxz,xzcat,lzma,unlzma,lzcat dkcz0123456789 _ _
gpg _ o _ --dearmor --batch --yes --import";

/// Letters and long options of the other programs that name a program to run, or
/// a list of files or options.
const HIDDEN_INPUT: &str = "\
rg _ --pre --hostname-bin
ag,ack x --pager --files-from
fd,fdfind xX --exec-batch
tree _ --fromfile --fromtabfile
ctags L --options
npm _ --script-shell
rsync e --rsh --rsync-path --files-from
scp SoF
curl K --config
wget ie --input-file --execute --config --use-askpass";

/// The most parts read of one word, and the most of them inside one another.
const MAX_WORD_PARTS: usize = 1024;
const MAX_PART_DEPTH: usize = 128;

/// The characters after which a part of a word starts.
const PART_SEPARATORS: [char; 5] = ['@', '=', ':', ',', ';'];

pub(super) struct Judge<'a> {
    root: PathBuf,
    root_real: PathBuf,
    snapshot: &'a RecordSnapshot,
    allowed_read_dirs: Vec<PathBuf>,
    protected: Vec<PathBuf>,
    /// The command was read, but it cannot be relaxed.
    limited: bool,
    unpacked: bool,
}

/// How far the parts of one word have been read.
#[derive(Default)]
struct Parts {
    /// The parts already compared: another reading of one finds nothing new.
    seen: HashSet<String>,
    depth: usize,
    /// The word has more parts, or deeper ones, than are read one by one.
    too_many: bool,
}

impl<'a> Judge<'a> {
    pub(super) fn new(
        root: &Path,
        snapshot: &'a RecordSnapshot,
        allowed_read_dirs: &[PathBuf],
    ) -> Self {
        let root = paths::normalize_absolute(root);
        let mut dirs = Vec::new();
        for dir in allowed_read_dirs {
            let dir = paths::normalize_absolute(dir);
            dirs.push(paths::resolve_nearest_existing(&dir));
            dirs.push(dir);
        }
        Self {
            root_real: paths::resolve_nearest_existing(&root),
            root,
            snapshot,
            allowed_read_dirs: dirs,
            protected: paths::protected_places(),
            limited: false,
            unpacked: false,
        }
    }

    /// Whether the readable command may be relaxed, or its refusal.
    pub(super) fn may_relax(mut self, script: &Script) -> Result<bool, ContainerBashRefusal> {
        let start = [Folder::new(&self.root)];
        match self.script(script, &start) {
            Ok(()) => Ok(!self.limited),
            Err(Stop::NotReadable) => Ok(false),
            Err(Stop::Refused(refusal)) => Err(refusal),
        }
    }

    fn script(&mut self, script: &Script, start: &[Folder]) -> Checked {
        let home = self.snapshot.home.clone();
        let mut walk = Walk {
            home: &home,
            visit: |simple: &Simple, folders: &[Folder]| self.simple(simple, folders),
            overflow: false,
        };
        walk.run(script, start)?;
        let overflow = walk.overflow;
        self.limited |= overflow;
        Ok(())
    }

    fn simple(&mut self, simple: &Simple, folders: &[Folder]) -> Checked {
        for target in &simple.redirects {
            self.limited |= target.dynamic;
            self.substitutions(target, folders)?;
            self.word(target, Role::Use, folders)?;
        }
        for word in &simple.words {
            self.substitutions(word, folders)?;
        }
        let Some(command) = invocation(&simple.words) else {
            return Ok(());
        };
        let prints = TEXT_PRINTERS.contains(&command.name.as_str());
        self.limited |= simple
            .words
            .iter()
            .any(|word| word.dynamic && (!prints || std::ptr::eq(word, command.program)))
            || command.wrapper_words.iter().any(|word| word.dynamic);
        for word in &command.wrapper_words {
            self.word(word, Role::Use, folders)?;
        }
        if command.program.text().contains('/') {
            self.word(command.program, Role::Use, folders)?;
        }
        self.joined_values(command.args, folders)?;
        // The program would run or open something that is not judged.
        self.limited |= matches!(
            command.name.as_str(),
            "doas" | "gosu" | "su-exec" | "strace" | "ltrace"
        ) || command
            .args
            .iter()
            .any(|word| has_hidden_input(&command.name, word))
            || !has_known_options(&command.name, command.args)
            || !names_its_text(&command.name, command.args);
        self.program(&command, folders)
    }

    /// Every tail of a short option can be a value that is joined to it.
    fn joined_values(&mut self, args: &[Word], folders: &[Folder]) -> Checked {
        for text in args.iter().map(Word::text) {
            let Some(bundle) = text.strip_prefix('-').filter(|rest| !rest.starts_with('-')) else {
                continue;
            };
            for (index, _) in bundle.char_indices().skip(1) {
                match self.pieces(&bundle[index..], Role::Use, folders) {
                    // No option is known, so the tail can also be letters.
                    Err(Stop::Refused(_)) => self.limited = true,
                    checked => checked?,
                }
            }
        }
        Ok(())
    }

    fn substitutions(&mut self, word: &Word, folders: &[Folder]) -> Checked {
        word.subs
            .iter()
            .try_for_each(|sub| self.script(sub, folders))
    }

    /// Compare a folder that becomes the base of later words. A `..` or a link
    /// in it leaves open where those words start.
    fn enter(&mut self, base: &str, role: Role, folders: &[Folder]) -> Result<Vec<Folder>, Stop> {
        let mut entered = Vec::new();
        for folder in folders {
            let next = folder.enter(base);
            if next.resolved != without_links(&folder.resolved, base) {
                return Err(Stop::NotReadable);
            }
            entered.push(next);
        }
        if Path::new(base)
            .components()
            .any(|part| part == Component::ParentDir)
        {
            return Err(Stop::NotReadable);
        }
        self.path(base, role, folders)?;
        Ok(entered)
    }

    fn program(&mut self, command: &Invocation<'_>, folders: &[Folder]) -> Checked {
        let args: Vec<&Word> = command.args.iter().collect();
        if self.unpacked
            && matches!(
                command.name.as_str(),
                "rm" | "rmdir" | "unlink" | "shred" | "mv" | "chmod" | "chown" | "chgrp"
            )
        {
            // The archive may have put a link in the way.
            self.limited = true;
        }
        match command.name.as_str() {
            "cd" | "test" | "[" | "stat" | "df" | "lsblk" | "realpath" | "readlink"
            | "basename" | "dirname" => self.all(&args, Role::Name, folders),
            name if TEXT_PRINTERS.contains(&name) => args.iter().try_for_each(|word| {
                if word.is_quoted_text() {
                    self.shown_text(word, folders)?;
                }
                if !is_sentence(word) {
                    return self.plain_word(word, Role::Name, folders);
                }
                let text = word.text();
                if text.contains('/') {
                    self.path(&text, Role::Name, folders)?;
                }
                Ok(())
            }),
            "ls" if has_flag(&args, 'R', "--recursive") => self.walker(&args, 0, folders),
            "ls" => self.all(&args, Role::Name, folders),
            "mkdir" | "touch" => self.all(&args, Role::Destination, folders),
            "cp" | "mv" | "install" => self.copy(&args, folders),
            "tar" | "gtar" | "bsdtar" => self.tar(&args, folders),
            "unzip" => self.unzip(&args, folders),
            "find" => self.find(&args, folders),
            "du" => {
                let role = Role::Depth(du_depth(&args));
                self.all(&args, role, folders)?;
                self.walked_folder(&args, 0, role, folders)
            }
            "git" => self.git(&args, folders),
            "make" | "gmake" => self.make(&args, folders),
            "grep" | "egrep" | "fgrep" => self.grep(&args, folders),
            "rg" | "ag" | "ack" | "fd" | "fdfind" | "rgrep" => self.walker(&args, 1, folders),
            "tree" => self.walker(&args, 0, folders),
            "ctags" if has_flag(&args, 'R', "--recurse") => self.walker(&args, 0, folders),
            "npm"
                if args
                    .iter()
                    .any(|word| matches!(word.text().as_str(), "pack" | "publish")) =>
            {
                self.walker(&args, 1, folders)
            }
            name @ ("sed" | "gsed" | "awk" | "gawk" | "mawk" | "nawk") => {
                let (long, is_readable): (_, fn(&str) -> bool) = if name.ends_with("sed") {
                    ("--expression", sed_text_is_readable)
                } else {
                    ("--source", awk_text_is_readable)
                };
                let args = if name.ends_with("awk") {
                    self.without_awk_values(&args, folders)?
                } else {
                    args
                };
                self.filter(
                    &args,
                    &["-e", long],
                    &["-f", "--file"],
                    is_readable,
                    folders,
                )
            }
            "jq" => self.filter(&args, &[], &["-f", "--from-file"], |_| true, folders),
            name => match interpreter_letters(name) {
                Some(letters) => self.interpreter(&args, letters, folders),
                None => self.other(&args, folders),
            },
        }
    }

    fn all(&mut self, words: &[&Word], role: Role, folders: &[Folder]) -> Checked {
        words
            .iter()
            .try_for_each(|word| self.word(word, role, folders))
    }

    /// A program that is not in a table of its own.
    fn other(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        // A value that is joined to a letter would start in the new folder.
        let has = |found: fn(&str) -> bool| args.iter().any(|word| found(&word.text()));
        self.limited |= has(|text| text == "-C" || text.starts_with("--directory"))
            && has(|text| {
                let rest = text.strip_prefix('-').filter(|rest| !rest.starts_with('-'));
                rest.is_some_and(|rest| rest.chars().skip(1).any(|ch| !ch.is_ascii_digit()))
            });
        self.base_option(args, folders)?;
        self.all(args, Role::Use, folders)
    }

    /// `-C D` of a program whose option is not known: `D` may move the base.
    fn base_option(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let mut index = 0usize;
        while index < args.len() {
            index += 1;
            if let Some(base) = self.base_word(args, &mut index) {
                let entered = self.enter(&base, Role::Use, folders)?;
                self.limited |= !self.all_inside(&entered);
            }
        }
        Ok(())
    }

    fn all_inside(&self, folders: &[Folder]) -> bool {
        folders
            .iter()
            .all(|folder| self.is_inside(&folder.resolved))
    }

    /// A program that walks folders. `names` operands in front are no paths.
    fn walker(&mut self, args: &[&Word], names: usize, folders: &[Folder]) -> Checked {
        self.all(args, Role::Use, folders)?;
        self.walked_folder(args, names, Role::Use, folders)
    }

    /// Without a path such a program walks the current folder. A word after an
    /// option can be its value, so then the command may name no path.
    fn walked_folder(
        &mut self,
        args: &[&Word],
        names: usize,
        role: Role,
        folders: &[Folder],
    ) -> Checked {
        let is_operand = |index: &usize| !args[*index].is_option();
        let operands = (0..args.len()).filter(is_operand);
        if operands.clone().count() <= names {
            return self.current_folder(role, folders);
        }
        let sure = operands.filter(|index| *index == 0 || !args[index - 1].is_option());
        let sure = sure.count() > names;
        self.limited |= !sure
            && folders.iter().any(|folder| {
                !self.is_inside(&folder.resolved) && self.is_parent(&folder.resolved)
            });
        Ok(())
    }

    fn current_folder(&mut self, role: Role, folders: &[Folder]) -> Checked {
        self.path(".", role, folders)
    }

    fn copy(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let CopyWords {
            mut sources,
            mut target,
            unclear,
        } = CopyWords::new(args, &self.snapshot.home);
        if unclear {
            return Err(Stop::NotReadable);
        }
        for word in args.iter().filter(|word| word.is_option()) {
            if !word.text().starts_with("--target-directory=") {
                self.word(word, Role::Use, folders)?;
            }
        }
        if target.is_none() && sources.len() > 1 {
            target = sources
                .pop()
                .map(|last| expand_home(last, &self.snapshot.home));
        }
        self.all(&sources, Role::Use, folders)?;
        let Some(target) = target else {
            return Ok(());
        };
        self.pieces(&target, Role::Destination, folders)?;
        for source in sources {
            let source = expand_home(source, &self.snapshot.home);
            match source.trim_end_matches('/').rsplit('/').next() {
                None | Some("" | "." | "..") => self.path(&target, Role::Extraction, folders)?,
                Some(name) => self.path(&format!("{target}/{name}"), Role::Use, folders)?,
            }
        }
        Ok(())
    }

    fn tar(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let first = args.first().map(|word| word.text()).unwrap_or_default();
        let unpacks = first.contains('x') && !first.starts_with("--")
            || has_flag(args, 'x', "--extract")
            || has_flag(args, 'x', "--get");
        let role = if unpacks { Role::Extraction } else { Role::Use };
        let mut current = folders.to_vec();
        let mut index = 0usize;
        while let Some(word) = args.get(index).copied() {
            let text = word.text();
            index += 1;
            if let Some(base) = self.base_word(args, &mut index) {
                current = self.enter(&base, role, &current)?;
            } else if text.starts_with("--") {
                self.word(word, Role::Use, &current)?;
            } else if index == 1 || word.is_option() {
                // Letters; the value of `f` is the next word.
            } else {
                self.word(word, Role::Use, folders)?;
                self.word(word, Role::Use, &current)?;
            }
        }
        if unpacks {
            self.unpacked = true;
            // Without a base this is the folder of the command.
            self.current_folder(role, &current)?;
        }
        Ok(())
    }

    fn unzip(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let target = args.iter().position(|word| word.text() == "-d");
        for (index, word) in args.iter().enumerate() {
            let is_target = target.is_some_and(|at| at + 1 == index);
            let role = if is_target {
                Role::Extraction
            } else {
                Role::Use
            };
            self.word(word, role, folders)?;
        }
        self.unpacked = true;
        match target {
            Some(_) => Ok(()),
            None => self.current_folder(Role::Extraction, folders),
        }
    }

    /// The folder of `-C D`, `--directory D` or `--directory=D`; `index` stands
    /// after the option and moves over `D`.
    fn base_word(&self, args: &[&Word], index: &mut usize) -> Option<String> {
        let text = args[*index - 1].text();
        if text == "-C" || text == "--directory" {
            let value = args.get(*index)?;
            *index += 1;
            return Some(expand_home(value, &self.snapshot.home));
        }
        let value = text.strip_prefix("--directory=")?;
        Some(home_text(value, &self.snapshot.home))
    }

    fn find(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let (starts, tests) = find_parts(args);
        let texts: Vec<String> = tests.iter().map(|word| word.text()).collect();
        let (parts, known) = find_tests(&texts);
        self.limited |= !known;
        let has = |names: &[&str]| parts.iter().any(|(test, _)| names.contains(test));
        let role = if has(&["-ls", "-printf"]) {
            Role::Use
        } else if selects_by_name(&parts) {
            Role::Name
        } else {
            let depth = parts.iter().find(|(test, _)| *test == "-maxdepth");
            let depth = depth.and_then(|(_, value)| value.parse().ok());
            Role::Depth(depth)
        };
        // Only where every side has its own name does the depth not count.
        let depths = texts.iter().filter(|text| *text == "-maxdepth").count();
        self.limited |= depths > 1 && (role != Role::Name || !has(&["-o", "-or"]));
        self.all(&starts, role, folders)?;
        if starts.is_empty() {
            self.current_folder(role, folders)?;
        }
        self.all(&tests, Role::Name, folders)
    }

    fn git(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let mut folders = folders.to_vec();
        let mut index = 0usize;
        while let Some(word) = args.get(index) {
            match word.text().as_str() {
                "--no-pager" => index += 1,
                "-C" => {
                    if let Some(value) = args.get(index + 1) {
                        let base = expand_home(value, &self.snapshot.home);
                        folders = self.enter(&base, Role::Use, &folders)?;
                    }
                    index += 2;
                }
                _ => break,
            }
        }
        let args = args.get(index..).unwrap_or_default();
        let Some((subcommand, args)) = args.split_first() else {
            return Ok(());
        };
        // Another option can move the folder or hide the subcommand.
        self.limited |= subcommand.is_option();
        self.word(subcommand, Role::Use, &folders)?;
        let has = |text: &str| args.iter().any(|word| word.text() == text);
        self.limited |= match subcommand.text().as_str() {
            "clone" => has_flag(args, 'u', "--upload-pack"),
            "rebase" | "difftool" => has_flag(args, 'x', "--exec"),
            "bisect" => has("run"),
            "submodule" => has("foreach"),
            name => name == "filter-branch",
        };
        match subcommand.text().as_str() {
            "add" | "clean" => self.walker(args, 0, &folders),
            // The first word can be the action.
            "stash" => self.walker(args, 1, &folders),
            "commit" => self.git_commit(args, &folders),
            _ => self.all(args, Role::Use, &folders),
        }
    }

    fn git_commit(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let mut message_next = false;
        for word in args {
            let text = word.text();
            if std::mem::take(&mut message_next) {
                self.shown_text(word, folders)?;
                continue;
            }
            message_next = word.is_option() && !text.starts_with("--") && text.ends_with('m');
            self.word(word, Role::Use, folders)?;
        }
        if has_flag(args, 'a', "--all") {
            self.current_folder(Role::Use, folders)?;
        }
        Ok(())
    }

    fn make(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let mut folders = folders.to_vec();
        let mut index = 0usize;
        while let Some(word) = args.get(index).copied() {
            index += 1;
            if let Some(base) = self.base_word(args, &mut index) {
                folders = self.enter(&base, Role::Use, &folders)?;
            } else {
                self.limited |= word.text().starts_with("SHELL=");
                self.word(word, Role::Use, &folders)?;
            }
        }
        Ok(())
    }

    /// Compare the words after `-F` and `-v`, and return the other words. What
    /// follows them is the program text.
    fn without_awk_values<'w>(
        &mut self,
        args: &[&'w Word],
        folders: &[Folder],
    ) -> Result<Vec<&'w Word>, Stop> {
        let mut rest = Vec::new();
        let mut words = args.iter().copied();
        while let Some(word) = words.next() {
            if !matches!(word.text().as_str(), "-F" | "-v") {
                rest.push(word);
            } else if let Some(value) = words.next() {
                self.word(value, Role::Use, folders)?;
            }
        }
        Ok(rest)
    }

    /// `sed`, `awk` and `jq`: one word is a program, the others are files.
    fn filter(
        &mut self,
        args: &[&Word],
        text_options: &[&str],
        file_options: &[&str],
        is_readable: fn(&str) -> bool,
        folders: &[Folder],
    ) -> Checked {
        let mut needs_text = !args.iter().any(|word| {
            let text = word.text();
            let name = text.split('=').next().unwrap_or("");
            text_options.contains(&name) || file_options.contains(&name)
        });
        let mut index = 0usize;
        while let Some(word) = args.get(index).copied() {
            index += 1;
            let text = word.text();
            if text_options.contains(&text.as_str()) {
                if let Some(program) = args.get(index) {
                    self.limited |= !is_readable(&program.text());
                    self.program_text(&program.text(), Role::Name, folders)?;
                }
                index += 1;
            } else if let Some((name, program)) = text.split_once('=')
                && text_options.contains(&name)
            {
                self.limited |= !is_readable(program);
                self.program_text(program, Role::Name, folders)?;
            } else if needs_text && !word.is_option() && !text.is_empty() {
                needs_text = false;
                self.limited |= !is_readable(&text);
                self.program_text(&text, Role::Name, folders)?;
            } else {
                self.word(word, Role::Use, folders)?;
            }
        }
        Ok(())
    }

    fn interpreter(&mut self, args: &[&Word], letters: &str, folders: &[Folder]) -> Checked {
        let mut text_next = false;
        for word in args {
            let text = word.text();
            if std::mem::take(&mut text_next) {
                self.program_text(&text, Role::Use, folders)?;
                continue;
            }
            if word.is_option() && !text.starts_with("--") {
                text_next = text.ends_with(|ch| letters.contains(ch));
                // The program text is joined to its option.
                self.limited |= !text_next && text.contains(|ch| letters.contains(ch));
            }
            self.limited |= text.starts_with("--eval") || text.starts_with("--print");
            self.word(word, Role::Use, folders)?;
        }
        self.base_option(args, folders)
    }

    /// The search text is compared as text, every other operand as a file.
    fn grep(&mut self, args: &[&Word], folders: &[Folder]) -> Checked {
        let texts: Vec<String> = args.iter().map(|word| word.text()).collect();
        let ends = texts.iter().any(|text| text == "--");
        let mut operand_is_text =
            !ends && !has_flag(args, 'e', "--regexp") && !has_flag(args, 'f', "--file");
        let mut index = 0usize;
        while let Some(word) = args.get(index).copied() {
            let text = &texts[index];
            let separate = matches!(text.as_str(), "-e" | "--regexp") && !ends;
            index += 1;
            if separate && let Some(value) = texts.get(index) {
                self.program_text(value, Role::Name, folders)?;
                index += 1;
            } else if let Some(value) = text.strip_prefix("--regexp=") {
                self.program_text(value, Role::Name, folders)?;
            } else if operand_is_text && !word.is_option() {
                operand_is_text = false;
                if word.is_pattern() {
                    self.word(word, Role::Use, folders)?;
                } else {
                    self.program_text(text, Role::Name, folders)?;
                }
            } else {
                self.word(word, Role::Use, folders)?;
            }
        }
        if has_flag(args, 'r', "--recursive") || has_flag(args, 'R', "--dereference-recursive") {
            return self.walked_folder(args, 1, Role::Use, folders);
        }
        self.base_option(args, folders)
    }

    /// Text that is only shown: in a sentence a name without `/` is no path.
    fn shown_text(&mut self, word: &Word, folders: &[Folder]) -> Checked {
        let text = word.text();
        if !is_sentence(word) {
            return self.program_text(&text, Role::Name, folders);
        }
        text_pieces(&text)
            .filter(|piece| piece.contains('/'))
            .try_for_each(|piece| self.program_text(piece, Role::Name, folders))
    }

    /// Compare the pieces of a program or message that can be a path. The role
    /// is `Use` for an interpreter, which can open any path in its text.
    fn program_text(&mut self, text: &str, role: Role, folders: &[Folder]) -> Checked {
        let opens = role == Role::Use;
        self.limited |= opens && (!self.all_inside(folders) || has_path_pattern(text));
        for piece in text_pieces(text) {
            let nameless = piece.chars().all(|ch| ch == '/');
            if nameless {
                // A division, an empty pattern, or the root folder.
                self.limited |= opens;
                continue;
            }
            self.pieces(&home_text(piece, &self.snapshot.home), role, folders)?;
            if let Some(slash) = piece.find('/') {
                self.path(&piece[slash..], Role::Name, folders)?;
            }
        }
        Ok(())
    }

    fn word(&mut self, word: &Word, role: Role, folders: &[Folder]) -> Checked {
        // The program could run quoted text.
        self.limited |= word.is_quoted_text();
        self.plain_word(word, role, folders)
    }

    fn plain_word(&mut self, word: &Word, role: Role, folders: &[Folder]) -> Checked {
        if word.is_pattern() {
            return self.pattern(word, folders);
        }
        let text = expand_home(word, &self.snapshot.home);
        if word.is_option() {
            return match text.split_once('=') {
                Some((_, value)) => self.part(value, role, folders),
                None => Ok(()),
            };
        }
        self.pieces(&text, role, folders)
    }

    /// A word and the parts of it that can be a path of their own.
    fn pieces(&mut self, text: &str, role: Role, folders: &[Folder]) -> Checked {
        let mut parts = Parts::default();
        self.nested_pieces(text, role, folders, &mut parts)?;
        if parts.too_many {
            self.flat_parts(text, role, folders)?;
        }
        Ok(())
    }

    fn nested_pieces(
        &mut self,
        text: &str,
        role: Role,
        folders: &[Folder],
        parts: &mut Parts,
    ) -> Checked {
        parts.too_many |= parts.depth > MAX_PART_DEPTH || parts.seen.len() >= MAX_WORD_PARTS;
        if parts.too_many || !parts.seen.insert(text.to_string()) {
            return Ok(());
        }
        let lower = text.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Ok(());
        }
        if lower.starts_with("file:") {
            match file_url_path(&text[5..]) {
                Some(path) => return self.path(path, role, folders),
                None => self.limited = true,
            }
        }
        self.path(text, role, folders)?;
        if let Some((_, rest)) = text.split_once('@') {
            self.nested_part(rest, role, folders, parts)?;
        }
        if let Some((_, rest)) = text.split_once('=') {
            self.nested_part(rest, role, folders, parts)?;
        }
        for separator in [':', ',', ';'] {
            if text.contains(separator) {
                for part in text.split(separator) {
                    self.nested_part(part, role, folders, parts)?;
                }
                return Ok(());
            }
        }
        Ok(())
    }

    fn nested_part(
        &mut self,
        text: &str,
        role: Role,
        folders: &[Folder],
        parts: &mut Parts,
    ) -> Checked {
        if text.is_empty() {
            return Ok(());
        }
        let text = home_text(text, &self.snapshot.home);
        parts.depth += 1;
        let checked = self.nested_pieces(&text, role, folders, parts);
        parts.depth -= 1;
        checked
    }

    fn part(&mut self, text: &str, role: Role, folders: &[Folder]) -> Checked {
        if text.is_empty() {
            return Ok(());
        }
        let text = home_text(text, &self.snapshot.home);
        self.pieces(&text, role, folders)
    }

    /// A word of very many parts would be read over and over, one part inside
    /// another (Issue #1674). Each stretch between separators is compared
    /// instead, and the command is not relaxed.
    fn flat_parts(&mut self, text: &str, role: Role, folders: &[Folder]) -> Checked {
        self.limited = true;
        for stretch in text.split(PART_SEPARATORS) {
            let stretch = home_text(stretch, &self.snapshot.home);
            self.path(&stretch, role, folders)?;
        }
        Ok(())
    }

    /// Compare one path in every folder: as spelled, resolved, and as a kernel
    /// opens it (links are followed before `..`).
    fn path(&mut self, text: &str, role: Role, folders: &[Folder]) -> Checked {
        if text.is_empty() || matches!(text, "/dev/stdin" | "/dev/stdout" | "/dev/stderr") {
            return Ok(());
        }
        let path = Path::new(text);
        for folder in folders {
            let lexical = paths::normalize_absolute(&folder.spelled.join(path));
            let resolved = paths::resolve_nearest_existing(&lexical);
            self.location(text, &lexical, &resolved, role)?;
            if path.components().any(|part| part == Component::ParentDir) {
                let opened = opened_path(&folder.resolved, path);
                self.location(text, &lexical, &opened, role)?;
            }
            if path.is_absolute() {
                break;
            }
        }
        Ok(())
    }

    fn location(&mut self, shown: &str, lexical: &Path, resolved: &Path, role: Role) -> Checked {
        if self
            .allowed_read_dirs
            .iter()
            .any(|dir| lexical.starts_with(dir) || resolved.starts_with(dir))
        {
            // The rules for the saved output of this session decide.
            self.limited = true;
            return Ok(());
        }
        if let Some(rejection) = paths::check_path_pair(lexical, resolved, true) {
            return Err(Stop::Refused(ContainerBashRefusal::from_rejection(
                &rejection, &self.root,
            )));
        }
        for path in [lexical, resolved] {
            if self.is_inside(path) || !self.is_parent(path) {
                continue;
            }
            let allowed = match role {
                Role::Name | Role::Destination => true,
                Role::Depth(depth) => {
                    if depth.is_none_or(|depth| depth > self.distance(path)) {
                        self.limited = true;
                    }
                    true
                }
                Role::Extraction => self.holds_spill_root(path),
                Role::Use => false,
            };
            if !allowed {
                return Err(Stop::Refused(ContainerBashRefusal::parent(
                    shown, &self.root,
                )));
            }
        }
        Ok(())
    }

    fn is_inside(&self, path: &Path) -> bool {
        path.starts_with(&self.root) || path.starts_with(&self.root_real)
    }

    fn is_parent(&self, path: &Path) -> bool {
        proc::is_proc_directory_path(path)
            || self
                .protected
                .iter()
                .any(|place| place != path && place.starts_with(path))
    }

    /// Names between a parent folder and the nearest protected place below it.
    fn distance(&self, path: &Path) -> usize {
        let depth = path.components().count();
        let process = proc::is_proc_directory_path(path).then_some(1);
        self.protected
            .iter()
            .filter(|place| place.starts_with(path))
            .map(|place| place.components().count() - depth)
            .chain(process)
            .min()
            .unwrap_or(0)
    }

    fn holds_spill_root(&self, path: &Path) -> bool {
        [&self.snapshot.spill_root, &self.snapshot.spill_root_real]
            .iter()
            .any(|root| root.parent() == Some(path))
    }

    fn pattern(&mut self, word: &Word, folders: &[Folder]) -> Checked {
        let mut text = word.pattern_text();
        if word.has_home_prefix() {
            text = format!("{}{}", self.snapshot.home.display(), &text[1..]);
        }
        let mut prefix = PathBuf::new();
        if text.starts_with('/') {
            prefix.push("/");
        }
        let mut rest: Vec<&str> = Vec::new();
        for part in text
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
        {
            if rest.is_empty() && !patterns::contains_pattern(part) {
                prefix.push(part);
            } else {
                rest.push(part);
            }
        }
        if rest.contains(&"..") {
            self.limited = true;
            rest.truncate(rest.iter().position(|part| *part == "..").unwrap_or(0));
        }
        for folder in folders {
            let lexical = paths::normalize_absolute(&folder.spelled.join(&prefix));
            let mut starts = vec![
                paths::resolve_nearest_existing(&lexical),
                opened_path(&folder.resolved, &prefix),
                lexical,
            ];
            starts.sort();
            starts.dedup();
            for start in starts {
                self.pattern_from(&start, &rest, &word.text())?;
            }
        }
        Ok(())
    }

    fn pattern_from(&mut self, start: &Path, rest: &[&str], shown: &str) -> Checked {
        if self
            .allowed_read_dirs
            .iter()
            .any(|dir| start.starts_with(dir))
        {
            self.limited = true;
            return Ok(());
        }
        let mut full = String::new();
        for part in patterns::path_components(start) {
            full.push('/');
            for ch in part.chars() {
                if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
                    full.push('\\');
                }
                full.push(ch);
            }
        }
        for part in rest {
            full.push('/');
            full.push_str(part);
        }
        let full = PathBuf::from(full);
        let parts = patterns::pattern_components(&full.to_string_lossy());
        let place = self.protected.iter().any(|place| {
            let names = patterns::path_components(place);
            let matched = parts
                .iter()
                .zip(&names)
                .all(|(part, name)| patterns::component_matches(part, name));
            matched && (parts.len() >= names.len() || !self.is_inside(&first(place, parts.len())))
        });
        if place
            || can_match_process(&parts)
            || paths::check_path_pair(&full, &full, true).is_some()
        {
            let rejection = paths::Rejection::Pattern(shown.to_string());
            return Err(Stop::Refused(ContainerBashRefusal::from_rejection(
                &rejection, &self.root,
            )));
        }
        let Some(matches) = patterns::expand_existing_matches(&full) else {
            self.limited = true;
            return Ok(());
        };
        let here = [Folder {
            spelled: self.root.clone(),
            resolved: self.root_real.clone(),
        }];
        matches
            .iter()
            .try_for_each(|matched| self.path(&matched.to_string_lossy(), Role::Use, &here))
    }
}

/// Finds a delete, move or rights change of the workspace root itself.
pub(super) struct RootChange<'a> {
    pub(super) root: &'a Path,
    pub(super) home: &'a Path,
}

impl RootChange<'_> {
    pub(super) fn is_in(&self, script: &Script) -> bool {
        self.in_script(script, &[Folder::new(self.root)])
    }

    /// The careful answer for a text that cannot be read in order: the root
    /// stands somewhere after a delete or move word.
    pub(super) fn is_in_unlexed(&self, text: &str) -> bool {
        let start = [Folder::new(self.root)];
        let mut changes = false;
        unlexed_words(text).any(|word| {
            let hit = changes && self.is_hit(&home_text(word, self.home), &start, true);
            changes |= matches!(base_name(word), "rm" | "rmdir" | "unlink" | "shred" | "mv");
            hit
        })
    }

    fn in_script(&self, script: &Script, start: &[Folder]) -> bool {
        let mut walk = Walk {
            home: self.home,
            visit: |simple: &Simple, folders: &[Folder]| {
                if self.in_simple(simple, folders) {
                    Err(())
                } else {
                    Ok(())
                }
            },
            overflow: false,
        };
        walk.run(script, start).is_err()
    }

    fn in_simple(&self, simple: &Simple, folders: &[Folder]) -> bool {
        let words = &simple.words;
        if words
            .iter()
            .flat_map(|word| &word.subs)
            .any(|sub| self.in_script(sub, folders))
        {
            return true;
        }
        let Some(command) = invocation(words) else {
            return false;
        };
        let args: Vec<&Word> = command.args.iter().collect();
        let (targets, with_parents) = match command.name.as_str() {
            "rm" | "rmdir" | "unlink" | "shred" => (operands(&args), true),
            "mv" => (CopyWords::new(&args, self.home).moved(), true),
            "chmod" | "chown" | "chgrp" => (operands(&args), false),
            "find" => {
                let (starts, tests) = find_parts(&args);
                let has = |name: &str| tests.iter().any(|word| word.text() == name);
                if !has("-delete") || ["-name", "-iname", "-path"].iter().any(|name| has(name)) {
                    return false;
                }
                if starts.is_empty() {
                    return folders.iter().any(|folder| self.is_root(&folder.resolved));
                }
                (starts, false)
            }
            _ => return false,
        };
        targets
            .iter()
            .filter(|word| !word.is_pattern() && !word.dynamic)
            .map(|word| expand_home(word, self.home))
            .any(|text| self.is_hit(&text, folders, with_parents))
    }

    fn is_hit(&self, text: &str, folders: &[Folder], with_parents: bool) -> bool {
        let root = paths::resolve_nearest_existing(self.root);
        !text.is_empty()
            && folders.iter().any(|folder| {
                let opened = opened_path(&folder.resolved, Path::new(text));
                [folder.enter(text).resolved, opened]
                    .iter()
                    .any(|path| self.is_root(path) || with_parents && root.starts_with(path))
            })
    }

    fn is_root(&self, path: &Path) -> bool {
        path == self.root || path == paths::resolve_nearest_existing(self.root)
    }
}

/// The operands of `cp`, `mv` and `install`.
struct CopyWords<'w> {
    /// Without a target option the last one is the target.
    sources: Vec<&'w Word>,
    /// The folder of `-t` or `--target-directory`.
    target: Option<String>,
    /// A joined or shortened spelling can hide the target folder.
    unclear: bool,
}

impl<'w> CopyWords<'w> {
    fn new(args: &[&'w Word], home: &Path) -> Self {
        let mut out = Self {
            sources: operands(args),
            target: None,
            unclear: false,
        };
        let options = args.iter().take_while(|word| word.text() != "--");
        for (index, word) in options.enumerate().filter(|(_, word)| word.is_option()) {
            let text = word.text();
            let group = !text.starts_with("--") && text.contains('t');
            out.unclear |= group && text != "-t"
                || text.starts_with("--t") && !text.starts_with("--target-directory");
            if let Some(value) = text.strip_prefix("--target-directory=") {
                out.target = Some(home_text(value, home));
            } else if matches!(text.as_str(), "-t" | "--target-directory")
                && let Some(value) = args.get(index + 1)
            {
                out.sources.retain(|source| !std::ptr::eq(*source, *value));
                out.target = Some(expand_home(value, home));
            }
        }
        out
    }

    /// The operands of `mv` that are moved away; all of them when the target is
    /// not clear.
    fn moved(mut self) -> Vec<&'w Word> {
        if self.target.is_none() && self.sources.len() > 1 && !self.unclear {
            self.sources.pop();
        }
        self.sources
    }
}

/// The tests and actions of a `find` with their values, and whether each is
/// known.
fn find_tests(texts: &[String]) -> (Vec<(&str, &str)>, bool) {
    let mut parts = Vec::new();
    let mut known = true;
    let mut words = texts.iter().map(String::as_str);
    while let Some(test) = words.next() {
        let valued = has_word(FIND_VALUED, test);
        known &= valued || has_word(FIND_PLAIN, test);
        let value = if valued { words.next() } else { None };
        parts.push((test, value.unwrap_or("")));
    }
    (parts, known)
}

/// Whether a `find` shows only names it was given: every side of an `-o` has a
/// name test before it prints, and a negation stands only before `-path`, which
/// narrows it.
fn selects_by_name(tests: &[(&str, &str)]) -> bool {
    let has = |names: &[&str]| tests.iter().any(|(test, _)| names.contains(test));
    if has(&[",", "-prune"]) || has(&["-o", "-or"]) && has(&["(", ")"]) {
        return false;
    }
    let mut named = false;
    for (index, (test, value)) in tests.iter().enumerate() {
        match *test {
            "-name" | "-iname" => named |= !value.trim_matches(['*', '?']).is_empty(),
            "-not" | "!" if tests.get(index + 1).is_none_or(|next| next.0 != "-path") => {
                return false;
            }
            "-print" | "-print0" if !named => return false,
            "-o" | "-or" if !std::mem::take(&mut named) => return false,
            _ => {}
        }
    }
    named
}

/// The path of a base when nothing below its first name is a link. A link of the
/// system in `/`, such as `/tmp`, is followed.
fn without_links(folder: &Path, base: &str) -> PathBuf {
    let path = folder.join(base);
    let mut parts = path.components();
    let top: PathBuf = parts.by_ref().take(2).collect();
    paths::normalize_absolute(&paths::resolve_nearest_existing(&top).join(parts.as_path()))
}

fn first(path: &Path, names: usize) -> PathBuf {
    path.components().take(names + 1).collect()
}

/// Whether a pattern can match a process folder of `/proc` or a sensitive
/// entry in one.
fn can_match_process(parts: &[String]) -> bool {
    let matches = |part: &String, name: &str| patterns::component_matches(part, name);
    let Some((proc, rest)) = parts.split_first() else {
        return false;
    };
    if !matches(proc, "proc") {
        return false;
    }
    let Some((process, rest)) = rest.split_first() else {
        return true;
    };
    let Some(entry) = rest.first() else {
        return patterns::contains_pattern(process)
            || proc::is_proc_directory_path(&Path::new("/proc").join(process));
    };
    [
        "environ", "mem", "cmdline", "fd", "root", "cwd", "maps", "auxv", "task",
    ]
    .iter()
    .any(|name| matches(entry, name))
}

/// The path a kernel opens: links in front of a `..` are followed first.
fn opened_path(folder: &Path, path: &Path) -> PathBuf {
    let mut current = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        folder.to_path_buf()
    };
    for part in path.components() {
        match part {
            Component::Normal(name) => {
                current = paths::resolve_nearest_existing(&current.join(name));
            }
            Component::ParentDir => {
                current.pop();
            }
            _ => {}
        }
    }
    current
}

/// The path of a plain `file:` URL, or `None` for any other form.
fn file_url_path(rest: &str) -> Option<&str> {
    let path = match rest.strip_prefix("//") {
        Some(after) => after.strip_prefix("localhost").unwrap_or(after),
        None => rest,
    };
    (path.starts_with('/') && !path.contains(['%', '?', '#', '[', ']', '{', '}'])).then_some(path)
}

/// The text with a home prefix replaced, also where a shell keeps the `~`: the
/// program may replace it.
fn home_text(text: &str, home: &Path) -> String {
    match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.display())
        }
        _ => text.to_string(),
    }
}

/// Whether a word is quoted text with white space.
fn is_sentence(word: &Word) -> bool {
    word.has_quotes && word.text().contains(char::is_whitespace)
}

fn text_pieces(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| ch.is_whitespace() || "'\"`()[]{},;<>|&\\".contains(ch))
        .filter(|piece| !piece.is_empty())
}

/// Whether a long option is `name` or a shortened spelling of it.
fn spells(text: &str, name: &str) -> bool {
    let text = text.split('=').next().unwrap_or(text);
    text.len() > 2 && name.starts_with(text)
}

fn has_flag(args: &[&Word], letter: char, long: &str) -> bool {
    args.iter().any(|word| {
        let text = word.text();
        spells(&text, long) || word.is_option() && !text.starts_with("--") && text.contains(letter)
    })
}

fn has_word(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|known| known == word)
}

/// The columns of a program in a table of options.
fn row(table: &'static str, name: &str) -> Option<Vec<&'static str>> {
    table.lines().find_map(|line| {
        let (names, columns) = line.split_once(' ')?;
        let is_named = names.split(',').any(|known| known == name);
        is_named.then(|| columns.split(' ').collect())
    })
}

/// Whether every option stands in the row of the program. A value that looks
/// like an option is not read, so each such word is an option.
fn has_known_options(name: &str, args: &[Word]) -> bool {
    let Some(columns) = row(KNOWN_OPTIONS, name) else {
        return true;
    };
    let (flags, alone, valued) = (columns[0], columns[1], columns[2]);
    let mut known = true;
    let mut words = args.iter().map(Word::text).enumerate();
    while let Some((index, mut text)) = words.next() {
        if index == 0 && name.ends_with("tar") && !text.starts_with('-') {
            // `xzf`: the value of `f` is the next word at any place.
            let end = if text.contains('f') { "f" } else { "" };
            text = format!("-{}{end}", text.replacen('f', "", 1));
        }
        let end = text.find('=').map_or(text.len(), |at| at + 1);
        known &= if matches!(text.as_str(), "-" | "--") || !text.starts_with('-') {
            true
        } else if text.starts_with("--") {
            columns[3..].contains(&&text[..end])
        } else {
            let mut rest = text[1..]
                .trim_start_matches(|ch| flags.contains(ch))
                .chars();
            let is_alone = rest.as_str().len() + 1 == text.len();
            match (rest.next(), rest.as_str()) {
                (None, _) => true,
                (Some(letter), "") => {
                    (valued.contains(letter) || is_alone && alone.contains(letter))
                        && words
                            .next()
                            .is_some_and(|(_, next)| next == "-" || !next.starts_with('-'))
                }
                (Some(letter), value) => {
                    // `-j4`, `-F:` or `-t,`
                    let separates = letter == 'F' || name == "sort" && letter == 't';
                    valued.contains(letter) && value.chars().all(|ch| ch.is_ascii_digit())
                        || separates && value.len() == 1 && !value.contains(char::is_alphanumeric)
                }
            }
        };
    }
    known
}

/// Whether an interpreter gets a script, a program text or a known module, and
/// does not read its program from the input. Every other program does.
fn names_its_text(name: &str, args: &[Word]) -> bool {
    let is_python = name.starts_with("python") || name.starts_with("pypy");
    if !is_python && !has_word("node nodejs perl ruby php lua Rscript", name) {
        return true;
    }
    let texts: Vec<String> = args.iter().map(Word::text).collect();
    let Some(at) = texts.iter().position(|text| !text.starts_with('-')) else {
        return texts.len() == 1 && has_word("--version -V -v", &texts[0]);
    };
    let (options, rest) = texts.split_at(at);
    let last = options.last().map_or("", String::as_str);
    let modules =
        "pip venv pytest unittest build json.tool http.server ensurepip compileall py_compile";
    let reads_module = |text: &String| is_python && !text.starts_with("--") && text.contains('m');
    let valued = "-W -X -I -r --require --import --input-type --check-hash-based-pycs";
    options.iter().all(|text| text != "-")
        && !(has_word(valued, last) || name == "php" && has_word("-d -c", last))
        && (!options.iter().any(reads_module) || last == "-m" && has_word(modules, &rest[0]))
}

/// Whether an option stands in the table of hidden inputs.
fn has_hidden_input(name: &str, word: &Word) -> bool {
    let text = word.text();
    row(HIDDEN_INPUT, name).is_some_and(|columns| {
        columns[1..].iter().any(|name| spells(&text, name))
            || word.is_option()
                && !text.starts_with("--")
                && text.contains(|ch| columns[0].contains(ch))
    })
}

/// Whether program text can hold a file pattern that a shell expands.
fn has_path_pattern(text: &str) -> bool {
    text.split(|ch: char| ch.is_whitespace() || "'\"`()".contains(ch))
        .filter(|piece| piece.contains('/'))
        .any(|piece| piece.contains(['*', '?', '[']) || piece.contains('{') && piece.contains(','))
}

fn awk_text_is_readable(text: &str) -> bool {
    !["system", "getline", "@", "ARGV"]
        .iter()
        .any(|word| text.contains(word))
        && !text.replace("||", "").contains('|')
        && !text
            .match_indices("print")
            .any(|(at, _)| prints_to_a_value(&text[at..]))
}

/// Whether the `print` of `awk` in front writes to a file whose name does not
/// start with written text. A `/` can open a pattern that holds a quote, so
/// after it no end of the statement is taken.
fn prints_to_a_value(text: &str) -> bool {
    let (mut quoted, mut divided) = (false, false);
    let mut chars = text.char_indices();
    while let Some((at, ch)) = chars.next() {
        match ch {
            '\\' => _ = chars.next(),
            '"' => quoted = !quoted,
            '/' if !quoted => divided = true,
            ';' | '}' | '\n' if !quoted && !divided => return false,
            '>' => {
                let name = text[at..].trim_start_matches(['>', ' ']);
                if !name.starts_with('"') || name.starts_with("\"\"") {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// One `s` command, or a list of `p`, `d`, `q` and `=`, each with its addresses.
fn sed_text_is_readable(text: &str) -> bool {
    if text.contains('\n') {
        return false;
    }
    let mut rest = after_sed_addresses(text);
    if let Some(substitution) = rest.strip_prefix('s') {
        let flags = substitution
            .chars()
            .next()
            .filter(|mark| *mark != '\\')
            .and_then(|mark| {
                let pattern = &substitution[mark.len_utf8()..];
                after_mark(after_mark(pattern, mark)?, mark)
            });
        return flags.is_some_and(|flags| {
            flags
                .chars()
                .all(|flag| "gpiI".contains(flag) || flag.is_ascii_digit())
        });
    }
    while let Some(next) = rest.strip_prefix(['p', 'd', 'q', '=']) {
        let next = next.trim_start();
        if next.is_empty() {
            return true;
        }
        let Some(next) = next.strip_prefix(';') else {
            return false;
        };
        rest = after_sed_addresses(next);
    }
    false
}

/// The text after `[addr[,addr]][!]`. What is no address stays in front.
fn after_sed_addresses(text: &str) -> &str {
    let after_one = |text: &'_ str| -> Option<usize> {
        let digits = text.len()
            - text
                .trim_start_matches(|ch: char| ch.is_ascii_digit())
                .len();
        match text.chars().next()? {
            '$' => Some(1),
            '/' => after_mark(&text[1..], '/').map(|rest| text.len() - rest.len()),
            _ => Some(digits).filter(|digits| *digits > 0),
        }
    };
    let text = text.trim_start();
    let Some(length) = after_one(text) else {
        return text;
    };
    let mut rest = &text[length..];
    if let Some(second) = rest.strip_prefix(',') {
        let Some(length) = after_one(second) else {
            return rest;
        };
        rest = &second[length..];
    }
    let rest = rest.trim_start();
    rest.strip_prefix('!').unwrap_or(rest).trim_start()
}

/// The text after the first `mark` that has no backslash in front.
fn after_mark(text: &str, mark: char) -> Option<&str> {
    let mut chars = text.char_indices();
    while let Some((index, ch)) = chars.next() {
        if ch == mark {
            return Some(&text[index + ch.len_utf8()..]);
        }
        if ch == '\\' {
            chars.next();
        }
    }
    None
}

/// The letters of the options that take program text.
fn interpreter_letters(name: &str) -> Option<&'static str> {
    if name.starts_with("python") {
        return Some("c");
    }
    match name {
        "node" | "nodejs" | "perl" => Some("e"),
        _ => None,
    }
}

/// The depth a `du` shows: 0 with `-s`, or the value of `-d`.
fn du_depth(args: &[&Word]) -> Option<usize> {
    let texts: Vec<String> = args.iter().map(|word| word.text()).collect();
    if has_flag(args, 's', "--summarize") {
        return Some(0);
    }
    let at = texts
        .iter()
        .rposition(|text| text == "-d" || text.starts_with("--max-depth"))?;
    let value = match texts[at].strip_prefix("--max-depth=") {
        Some(value) => value,
        None => texts.get(at + 1)?,
    };
    value.parse().ok()
}

/// The start folders of a `find`, and its tests and actions.
pub(super) fn find_parts<'w>(args: &[&'w Word]) -> (Vec<&'w Word>, Vec<&'w Word>) {
    let mut index = 0usize;
    while let Some(word) = args.get(index) {
        let text = word.text();
        match text.as_str() {
            "-H" | "-L" | "-P" | "--" => index += 1,
            "-D" => index += 2,
            _ if text.starts_with("-O") => index += 1,
            _ => break,
        }
    }
    let rest = args.get(index..).unwrap_or_default();
    let split = rest
        .iter()
        .position(|word| {
            let text = word.text();
            text.starts_with('-') || matches!(text.as_str(), "(" | ")" | "!" | ",")
        })
        .unwrap_or(rest.len());
    (rest[..split].to_vec(), rest[split..].to_vec())
}

/// Every word that is no option.
fn operands<'w>(args: &[&'w Word]) -> Vec<&'w Word> {
    let end = args.iter().position(|word| word.text() == "--");
    let mut index = 0..;
    let mut words = args.to_vec();
    words.retain(|word| {
        let after_end = index.next().zip(end).is_some_and(|(at, end)| at > end);
        after_end || !word.text().starts_with('-')
    });
    words
}
