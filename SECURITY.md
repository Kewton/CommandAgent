# Security Model

`commandagent` is a local-first coding agent for trusted workspaces and trusted
goals. It is designed to reduce accidental damage from model tool calls, not to
execute hostile projects or hostile instructions safely.

## Trust Boundary

- The active workspace is trusted. Do not run the agent on a repository whose
  scripts, package hooks, or source tree you would not run manually.
- The requested goal is trusted. A malicious prompt can still ask the agent to
  run dangerous commands or edit sensitive files.
- Bash commands are policy-checked before execution. Recognized filesystem
  write destinations (common mutating commands and output redirects) must stay
  under the canonical workspace root, including through existing symlinks;
  newly created workspace symlinks may not target paths outside that root.
  Lexical inspection cannot prove every indirect effect of an arbitrary
  program, so when an OS sandbox is available it also confines the writes and
  the home-credential reads performed inside a command or script, and — only for
  `--offline` — the network (see
  [OS Write, Read, and Network Sandbox](#os-write-read-and-network-sandbox)).
  Bash is not a complete sandbox: shell commands and invoked programs still run
  as the current OS user, network is confined only for `--offline` and only when
  the backend is applied, read confinement covers the home secret locations
  rather than every workspace credential on every platform, and the sandbox is
  absent when the backend is unavailable.

## Bash Expansion and Path Lexical Check

Before a Bash command starts, the lexical guard also refuses a command line that
combines shell expansion syntax (a dollar expansion other than `$?`, a backtick
substitution, a brace expansion, a nested shell invocation, a here-string, or a
process substitution) with any `/` outside single quotes. Shell words used for
the nested-shell, string/arithmetic/subscript-evaluating and declaration
built-in, and alias/indirection check are judged after quote removal; whole
words, identifier fragments, and both sides of an assignment are matched, with
long unique names matched inside a word and built-in names matched as whole
words or identifier fragments. Only word forms that can evaluate a string or
arithmetic expression or re-parse an assignment remain in that set; ordinary
execution/lookup prefixes and exports without function export are not counted
by it. Conditional forms count when the value option or arithmetic comparison
that activates evaluation is present. Independently of the preceding word, a
word with an array-subscript shape that contains expansion syntax counts, and
literal expansion syntax after an arithmetic-evaluating word counts. Outside
single quotes (including double quotes, ANSI-C quoting, and parameter-expansion
contexts), an escaped dollar or escaped backtick also counts as expansion
syntax even when the shell does not expand it at that point. On the
variable-assignment side, an assignment value (before quote removal,
including text inside single quotes) containing `$`, backtick, `;`, `&`, `|`,
`(`, `)`, `<`, `>`, newline, or backslash counts, as does a value containing
both `:` and `/` unless the whole value is one URL (`scheme://host[:port][/path]`,
with a letter-starting scheme of letters, digits, `+`, `.`, or `-`, a host
without `/` or `:` that contains `.` or is `localhost` whether or not a port is
present, a numeric port when present, and a path without `:`). Compound
assignments (`NAME=(` and `NAME+=(`), loop variable names or `for`/`select`
words after `in` with those command characters, `for`/`select` list words
containing both `:` and `/` (with the same whole-value URL exception), a
`for`/`select` without `in` whose following form reaches `do` or `{` after an
optional `;` or newline, a `NAME+=` assignment judged after quote removal, and
`getopts` words judged after quote removal also count. Quoted assignment words
after an earlier `export`, `env`, `declare`, `typeset`, `local`, or `readonly`
in the same simple command are judged after quote removal while their
pre-quote-removal value is checked by these assignment rules; redirects,
including redirect ampersands and redirect pipes, do not end this context. A
word starting with `NAME[` counts when its bracket depth never returns to zero,
including nested brackets. These variable-assignment-side rules refuse a line
only when it contains a non-exempt `/`; slashes inside single quotes count for
this condition. As complementary evaluation-side checks, words that assign to
array subscripts (including compound assignment forms), assignments to
integer-valued special shell variables, and `test`/`[` value-existence options
(`-v`) count as well. A `trap` invocation is excluded only when its whole simple
command exactly matches the narrow non-evaluating shape: the `trap` word, an
optional option terminator, one independent empty-quote or reset action word,
and plain signal tokens, or a display-only listing option followed by plain
signal tokens; any redirect, expansion, shell operator, quote concatenation,
non-plain token, or non-empty action counts, and multiple invocations are
judged separately at simple command and frame boundaries. An alias word, an
assignment value naming a nested shell word, or enabling alias expansion also
counts. For
both the expansion-side and variable-assignment-side rules, a slash is exempt
only when its whole space/tab-delimited token is a plain path matching the
narrow system-prefix allowlist (`/usr`, `/bin`, `/opt`, `/etc`, `/tmp`, or
`/dev/null`) with no `.`/`..` segments. As a best-effort addition, an outside
absolute path written after a separator in a system-prefix candidate is usually
refused as well, including inside single quotes; words judged as search
patterns or display text remain excluded. This is not a guarantee for strings
that another program interprets. This check is in addition to the
recognized write target and read-path checks and applies to the Bash tool. For
outside-workspace output annotation, word-based lexer rules are not used: a
line is marked only for an outside absolute-path candidate or when a
system-prefix candidate has a non-plain character followed later by another
`/`.

A search-path assignment check covers the assignment word for a listed
search-path variable (for example `PATH` or `PYTHONPATH`), wherever that word
stands: at the start of a command, after `env`, `export`, a `VAR=` argument to
another program, or after `set -k`. Its value is checked: an entry that contains
a parent-directory component (absolute or relative), names a home-relative
location, a remaining glob, a quoted self-reference, a brace form that cannot be
resolved, a shell operator, or an unprovable expansion is refused; an entry that
stays in the workspace is still confined as a read and write target from the
workspace root and every working-directory candidate. After a command changes
the working directory, a relative search-path entry that contains a
parent-directory component is refused even when the value would stay inside the
workspace, matching the existing refusal of a relative path after such a
change.

On top of that value check, auxiliary checks are best-effort additions and not
a guarantee: they refuse most ways a listed name or an `env` word can set a
search-path variable. They cover a whole listed name on a line with a binding
built-in (`read`, `mapfile`, `readarray`, `getopts`, `coproc`, `wait`,
`printf -v`, or a keyword option for `set`/`shopt`), a `for`/`select` name, a
listed name or `env` on a line with an indirect built-in (`eval`, `trap`,
`alias`, `compgen`, `complete`, `bind`, or a declarer with an option), an
unquoted or declarer subscript word, and an `env` option that selects a path or
parses a string (`-P`, `-S`, `--path`, `--split-string`). These include the
existing `env -P`, `read` / `printf -v` / `mapfile`, `xargs`, and alias forms:
most are refused by the auxiliary checks, but a form no simpler than the limits
below can still get through.

Command text that one of the following tools hands to a shell is also read as a
command, and the static paths in it are checked:

- text that is always run by a shell: `eval`, the action of `trap`, `watch`;
- the value of a command option: `-c` of the shells, of `su`, `flock` and
  `script`, and of `npx` and `npm exec`;
- the words that are run as a command by `find -exec`, `xargs`, `parallel`,
  `npx`, `npm exec`, and prefixes such as `timeout` and `nice`; the two rules
  above apply to them.

At most 4 levels, 64 texts, and 1024 readings of a tool are read for one command;
a command beyond that, or with a text that cannot be read, is refused. After an
option that the check does not know, the later words are read as text too. Only words without a variable or a
command substitution are judged; another word is refused only when its fixed part
already leaves the workspace. Such words include a path that a command inside a
substitution reads.

Where a variable, a default value or a command substitution stands before or in
place of the first word of a command, the check also reads, within that one
command, what a shell could still run:

- the words behind that word;
- the command with a name written out in its place, when the command itself
  writes the name: a default value (`${X:-eval}`, `${X:=eval}`), a literal
  assignment or array, `echo`, `printf`, `which`, `command -v` or `type -p` in a
  substitution, or a here-document or here-string given to `cat` there. Such
  values and the characters around them are also put together into one name;
- the value of a `-c` right behind that word, as shell text. It is not read when
  a name in the word points to Python, `jq`, a search tool or an SQL client,
  when the word stands for `git` (a variable named `GIT` or `GIT_BIN`, or a
  default or printed value of `git`), when every value that the command writes
  for the word names one of these programs, or when the variable is named `SSH`,
  `DOCKER`, `PODMAN` or `KUBECTL`. Behind those four names, no word is looked
  for behind the value of an option either.

So a `-c` value that another program takes can be refused when, read as a shell
reads it, it names a path that leaves the workspace. A command that passes the
bounds of this reading (1 MiB of candidates in all, or 4,096 command words) is
refused.

The remaining limits of this reading, by kind: text
given as a configuration value (version control settings, `make` variables,
options of transfer tools); text for another machine or container; programs in
another language; a shell that reads standard input or a here-document; words
whose value is known only at run time; matching changed by shell options; and
tools that are not listed above.

Of a command whose first word is known only at run time, these stay unread:

- a value from outside the command, such as an environment variable: the command
  does not say it;
- a value that the command makes only as it runs: from a loop, `read`, `+=`,
  positional parameters, or another variable or a substitution in an assignment;
- a name made by changing a value or building it another way (`${X#…}`,
  `${X%…}`, `${X/…}`, a `${X:0}` slice, `${!V}` indirection, `printf -v`, a
  `printf` format or other escapes, another printing command, `cat` with a file
  besides), or a later element of an array; where
  variables with several values are joined, not every combination is tried;
- what only the run-time value holds: a tool, an option or further words (a
  variable that holds `sh -c`), and a text that the program takes in another way
  than right behind it with `-c` (as `eval` or `trap` take it);
- a `-c` value that the rules above leave out.

A folder that such a command changes is not used when the later commands are
judged. A script file
that a shell runs is not such a text. A tool that starts the text in another
folder by itself (a login shell of `su`, `find -execdir`) is judged from the
folder of the command. A folder or a variable that the text of `eval` changes is
not used when the commands after it are judged.

Remaining limits of this lexical check:

- Quote removal makes a quoted or escaped shell or alias word count wherever it
  appears; there is no command-position exception. A standalone `.` or `source`
  word is counted as a nested shell invocation only when an argument follows
  it, and neither word is counted when it is a path basename. Only space and tab
  separate words for this rule; other whitespace characters are ordinary
  characters, while a newline still ends a line.
- The limits in this list describe the checks of the command line itself; the
  reading of shell text above adds refusals on top of them.
- For the expansion-side rule only, a line whose only `/` characters are inside
  single quotes is not counted, for example the body of a script passed as a
  quoted argument to `sh -c '…'`. Escaped dollars and escaped backticks inside
  single quotes are likewise treated as literal text for this rule. This
  limitation does not apply to the variable-assignment-side rules: when one of
  those rules matches, a `/` inside single quotes still counts toward the
  non-exempt-slash condition. As a best-effort addition, an outside path
  written after a system prefix is usually refused even inside single quotes;
  this is not a guarantee for strings that another program interprets. Such a
  command may still be allowed or refused by the other lexical checks.
- Lexical inspection cannot follow every indirect reference: a value assembled
  at run time, an alias or variable whose target name is not visible in the
  quoted text, or a name produced by a built-in whose behavior cannot be
  resolved statically remains outside what this check can prove. Paths that
  another program assembles from its argument or environment-variable values
  (for example an external command that rewrites arguments into a path, or a
  language runtime that searches module paths from an environment-variable
  list) are not inspected.
- The check reads syntax only and does not count glob characters, so glob
  expansion still relies on the existing expansion proof. It does not inspect
  variable values, scripts in other files, or arguments that `xargs` adds at run
  time.
  Forms that put values into variables through `read`, `printf -v`, `mapfile`,
  or similar built-ins are not counted by the variable-assignment-side rules;
  as a best-effort addition, an outside path written after a system prefix is
  usually refused (not a guarantee for strings that another program interprets),
  while other forms (such as code strings without that prefix) are not
  inspected.
- Code or command strings handed to another program by other means than the
  tools listed above (an inline script-language body, or a command carried
  through VCS configuration, for example) are not inspected by this lexical
  check, except that, as a best-effort addition, an outside path written after a system
  prefix is usually refused; this is not a guarantee for strings that another
  program interprets. Path lists that another program interprets as arguments
  (for example `env -P` or `java -cp`) are not inspected either, apart from the
  same best-effort check. Use `--sandbox required` when you need to prevent
  writes and reads of home secrets.
- The search-path checks leave these limits: in the code string passed to a
  shell with `-c`, to `eval`, or as the action of `trap`, entries that hold a
  variable and refused forms that name no path; code strings handed to
  `compgen -C`/`-W`, `complete -C`, or `bind -x` when quoting, escaping, or
  expansion splits a listed name; arithmetic and subscript integer values (creating an outward
  symlink named by the resulting integer is still refused); and arguments that
  another program interprets in its own option form rather than as an
  assignment word.
- `--sandbox required` does not close reads outside the workspace other than
  the home secret locations. When no kernel sandbox backend is applied (for
  example `--sandbox off`, an unavailable backend under the default `auto`, an
  old kernel, or a nested container), this lexical check is the only defence;
  use `--sandbox required` when you need to prevent writes and reads of home
  secrets.

## `--allow` and `--yes`

`--allow` installs a hard tool-class ceiling for a run. `read` admits
Read/Glob/Grep, `write` admits and auto-approves Write/Edit, and `bash:verify`
admits and auto-approves only Bash commands accepted by the shared verifier
policy; recognized direct filesystem-mutating Bash commands remain excluded.
Repeat the option or comma-separate selectors. Once an explicit list is used,
omitted classes are blocked before execution. `bash:verify` admits a command by
its classification only: the contents of any script the command invokes are
constrained only by the OS write sandbox, when it is applied, and not by the
classification.

`--yes` is the backward-compatible all-tools alias and also skips resume
confirmation. Neither option bypasses the recognized Bash write-destination
guard or the OS write sandbox. Use `--yes` only in a trusted workspace after
checking the goal and current branch: it does not turn Bash into a complete OS
sandbox and does not auto-kill unrelated local processes.

At run startup CommandAgent warns about a non-Git workspace or existing Git
changes. At exit it reports the final tracked/staged diff stat and untracked
files. The report describes final workspace state and may include changes that
predated the run.

`--offline` has two layers, and they are not the same guarantee.

- OS-blocked, when `--sandbox` applies a backend: outbound network connections
  are refused by the OS, so an arbitrary program the lexical guard cannot name
  (`python -c "urllib..."`, `node -e "fetch(...)"`) still cannot leave the
  machine. macOS (Seatbelt) denies every network operation except loopback
  (TCP and UDP) and unix sockets. Linux (Landlock ABI4, kernel 6.7) denies every TCP connect
  except the run's dev-server port(s). Landlock matches the port only, so the
  same port on an external host still connects and UDP is not restricted.
  Whether Landlock's TCP rule also covers a Multipath TCP (MPTCP,
  `IPPROTO_MPTCP`) socket's connect depends on the kernel; on a kernel where it
  does not, an MPTCP connect goes through, a limit of the same kind as UDP (CI
  records the observed result as the `issue672/mptcp` probe verdict). When
  the run's dev-server port cannot be derived — it is neither named in the goal
  nor a profile default — the allow list is empty and every TCP connect is
  denied, localhost included. Below ABI4 the network is not confined at all — the
  `bash_sandbox_status` reason says so. The runtime dependency setup runs inside
  this same sandbox, so a build backend (`setup.py`, an npm lifecycle script)
  cannot write outside the workspace.
- Lexical-only, always: `--offline` refuses runtime dependency setup and the
  Bash command families named in `--help` (npm/pnpm/yarn/cargo install, curl,
  wget). These checks do not change when a backend is applied; they still run
  first. Provider/API requests are CommandAgent's own traffic, outside the
  sandbox, and remain enabled.

When `--sandbox` is `off` or its backend is unavailable, `--offline` is
lexical-only: it blocks the named command families but not an arbitrary
network-capable program.

## Container Workspace Scope

`--workspace-scope container` is an opt-in option for a disposable container. It
relaxes the workspace path checks of Bash, Read, Write, and Edit: relative paths
still start at `--cwd`, `..` is normalized, and absolute paths outside the
workspace are allowed. It is refused with `--sandbox required`,
`COMMANDAGENT_RUN_BUDGET`, or a state directory that is the workspace itself,
one of its parent directories, or `/`; `--sandbox off` is allowed and keeps
lexical checks only.

- **Kept:** credential paths (home secret locations, the three `.env` name
  rules, `/run/secrets`, `/var/run/secrets`), `/proc` environment/memory/fd/
  cwd/root/maps/auxv paths, CommandAgent records and state (`.commandagent`, `.anvil`, state dir,
  workspace-external events/summary/trace/browser evidence, spill root, and
  completion contract), destructive commands, `--allow`, `--offline`, and
  profile-tool isolation. Read resolves symlinks and checks the resolved path;
  Write and Edit refuse a symlink as the last component; all three refuse
  non-regular files (Read lists folders and hides `.git/`, `node_modules/`,
  and `target/`). Read also opens the saved output of its own session: a
  regular file with one hard link that lies, after symlinks are resolved,
  inside that session's `bash` or `kev` folder; the folders are not listed.
  The whole result of a call, with the path and the note, is at most 24,000
  bytes and holds at most 400 lines of the file; when a line is left out, it
  says how to go on. Write and Edit refuse it. A refused record path or `/proc`
  Read goes back to the model and counts toward the run's limit of five path
  refusals.
- **Sandbox split:** with `--sandbox auto`, only a relaxed Bash command drops the
  workspace write confinement; every other Bash command, verification, and
  dependency setup keep it. macOS Seatbelt keeps the read denials and the
  write denial for records/state, home secrets, and workspace credentials, and
  re-allows the exact run temp directory last. Linux Landlock handles read
  rights and, from ABI 2, one `AccessFs::Refer` rule on `/`; on ABI 1
  cross-folder rename and hard link fail and moving a file from an unreadable
  location to a readable one is denied. With this option the `reason` field
  of `bash_sandbox_status`, from the event at run start on, also says that a
  relaxed command leaves the write confinement and names the limits of the kernel;
  an unavailable backend in `auto` adds a startup container clause.

Under `--workspace-scope container`, Bash is relaxed only for commands that can be read completely. Such a command consists of: simple commands joined by `&&`, `||`, `;`, `|`, or a newline, where a pipe leads only into programs that treat it as text or as an archive; literal words, with or without quotes; a literal `cd`; output redirection to a literal file; and `*`, `?`, `[..]` as operands of a few commands that only read. A quoted word that holds a space or a character such as `|`, `;`, `&`, `$`, or `(` is read only where it is printed, searched for, or compared as text. Relaxed: `make install`, `cp app /usr/local/bin/app`, `cd /tmp && mkdir b`. Not relaxed: `cp "$f" /tmp/`, `bash -c 'make install'`. `su`, `ssh`, `watch`, `parallel`, and similar programs are not read at all. A command that is not read completely keeps the ordinary checks and the OS confinement of Bash, and this option adds checks for it: reads of `/run/secrets` and `/var/run/secrets` are denied; `xargs` that deletes, moves, starts a shell, or starts a program named by a variable is refused; deleting, moving, or changing the rights of the workspace root itself is refused; and a word that names a protected place can be refused. The result can carry a one-line note. Text given to `python3 -c`, `node -e`, or `perl -e` and a `git commit -m` message are compared with the protected places too. In quoted text with a space that is only shown (`echo`, `printf`, a `git commit -m` message), a name without `/`, such as `.env`, is not compared. The full list is in the CLI reference.

One script call is relaxed as well, `[cd DIR &&] bash|sh FILE [ARGS]` for a regular file in the workspace: it runs as `./FILE` does and gets no `BASH_ENV` or `ENV`. The content of the script is not checked.

Every word written in a relaxed command, every redirect target, and every `cd` folder is compared with the protected places: credential files, `/run/secrets`, `/var/run/secrets`, `/proc` process entries, and CommandAgent records and state. A path that a program builds is not seen. A parent folder of a protected place outside the workspace may be listed by name, be the destination of a new file, or be entered with `cd`; reading it recursively, unpacking into it (except `/tmp`), deleting it, moving it, or changing its rights is refused. A name inside a protected place can appear in the output of a search by name such as `find / -name pmars`. A pattern that can match a protected place, such as `ls /tmp/*` or `ls /*`, is refused.

A deletion or move with `xargs`, a shell that `xargs` starts, and a program that `xargs` takes from a variable are refused under this option, also after `find`, also when the rest of the command cannot be read, and also inside quoted shell text, because the targets cannot be decided from the text.

The text check reduces accidents; the boundary is the disposable container together with the OS sandbox. Only the places listed above are protected: deleting a system folder such as `/usr` or `/etc` is not refused.

The text check does not see:

- a file that a program opens itself, or a path that a program builds or selects with a pattern (`python3 -c "open('/opt/' + 'data')"`);
- the text of a program that is in a file (`awk -f x.awk`), also when an earlier command wrote it (`echo '..' > run.sh && ./run.sh`);
- a program other than the common search and archive tools that walks the current folder;
- what a copy takes along: `cp -r . /opt/app` also copies `.env` and the records.

For a relaxed command on Linux, the OS sandbox does not protect:

- records and state: a program started from Bash can rewrite record and state files;
- records and `.env` inside the workspace;
- the credentials in the home folder against writing or deleting;
- the names inside a protected folder: a program can list them, but it cannot read the contents.

With `--sandbox off` or an unavailable backend only the text check applies.

When a command that was not relaxed is refused by the path check or fails under the OS confinement, one short line may appear in the result: it says that the command, or its segments, was handled without the relaxation. It names no cause; simple commands with literal words are more likely to be relaxed.

Documented limits of `--workspace-scope container`:

- The destructive-command checks stay in force under this option. For `rm -rf`,
  the forms `rm -rf /...` and `rm -rf ./...` stay refused unless the command is
  relaxed and the text is a plain `rm` call: `rm` is the first word of a
  command, and the text is not inside quotes or the text of another program. A
  command with a backslash, parentheses, backticks, a comment, or a heredoc
  outside quotes stays refused too. The other texts of these checks are refused
  as before.
- The summary line does not appear when the run ends with an internal error
  (panic). In that case, `run_start` in `events.jsonl` shows it.
- When you use this option, treat every environment variable of the
  CommandAgent process, including provider keys, as readable by commands
  started from Bash. The text checks refuse visible `/proc/<pid>/environ`
  paths, but they cannot stop a program that opens such a path itself or a
  pathless command such as `ps eww` or `ps auxe`. Use keys that you can revoke,
  and only in a disposable container.
- On Linux a file created in the same command directly under a directory the
  read-allow expansion had to recurse into (for example `$HOME`) is unreadable in
  that command and readable in the next; files under `/tmp` and directly in the
  workspace/caches remain readable in the same command.
- Hard links with an innocent name to a credential or record inode, and replacing
  a verification command (`/usr/local/bin/...`) or a shared library to fake a
  verification, cannot be fully prevented in a writable container.
- `/dev/stdin`, `/dev/stdout`, and `/dev/stderr` are allowed in Bash
  only, as redirect target or operand; `/dev/std*` and `/dev/fd` are refused by
  Read, Write, and Edit.
- Proxy and package-index variables: child commands (Bash, verification,
  dependency setup, and browser checks) get `http_proxy`, `https_proxy`,
  `no_proxy`, the same names in upper case, and every name that starts with
  `PIP_` or `UV_`, with the values of the CommandAgent process. `ALL_PROXY`,
  provider keys, the variable named by `--api-key-env`, and all other names are
  not passed. Profile tools and artifact-contract adapters get none of them.
  With `--offline`, the six proxy names and every `PIP_` or `UV_` name that
  contains `PROXY` are not passed.
- Passwords and tokens in these variables are hidden in the output and in the
  records: as written in the URL, with `%xx` decoded, and as the base64 form of
  `user:password`. These are not hidden: a password or token shorter than 8
  characters (the run starts with a warning); a user name beside an ordinary
  password; a token in the path or the query of a URL; a token in a
  `*_USERNAME` variable; and what a command itself writes into a file.
- When the run warns that a variable is not passed, write the special characters
  of the user name and the password in the URL as `%xx`, and use a password of
  at least 8 characters that is not an ordinary word.
- Put `localhost,127.0.0.1` into `no_proxy`: checks of a local server see the
  proxy variables too. `apt` reads only the lower-case names.

## OS Write, Read, and Network Sandbox

`--sandbox auto|required|off` (default `auto`) adds an OS-level write sandbox, a
home-credential read sandbox, and (for `--offline`) a network sandbox at the
launch points the model can reach: the model Bash tool (the `bash:verify`
interval reuses the same function), the verification/acceptance commands, and
the runtime dependency setup (the Python `sh -c` and the `npm install`). The
sandbox is defense in depth; the lexical checks still run first and can refuse a
command before the shell starts.

- What the OS closes (when the backend is available): a write performed inside a
  command or script that the lexical guard cannot see — `sh -c 'cp ...'`,
  `eval`, `xargs`, `find -exec`, an interpreter's `open(..., 'w')`, `dd of=`,
  `sed -i` — and creating a hardlink to an inode outside the workspace. The only
  writable locations are the workspace, the run's temp directory, the known
  dependency caches, and device files such as `/dev/null`.
- Terminal isolation (Issue #667): a command runs in its own session with no
  controlling terminal (`setsid()` at spawn), so it cannot inject keystrokes into
  the terminal the run was started from with `TIOCSTI` — the kernel only allows
  `TIOCSTI` on the caller's controlling terminal, and the child no longer has
  one. It also cannot name a terminal device by path from inside the isolation:
  on Linux `/dev/pts` and `/dev/tty` (plus every existing `/dev/tty*` and
  `/dev/console`) are outside both the write allow list and the read allow list,
  and on macOS the profile re-denies `/dev/tty*` for writes and reads last, so a
  command can neither write to a terminal's slave nor re-open the run's terminal
  by path and read the keys the user types. `/dev/null`, `/dev/zero`,
  `/dev/urandom`, and the rest of `/dev` stay usable. `/dev/ptmx` is still
  openable, but that does not give a usable pty: the slave it would create
  (`/dev/pts/*` on Linux, `/dev/ttys*` on macOS) is refused, so a confined
  command cannot allocate a pty (`openpty`, `script`, `expect`, `pexpect` fail).
  That pty loss is the cost of closing terminal reads and writes (Issue #667);
  allocating a pty worked before #667. A terminal
  standard input is replaced with `/dev/null`, so the command's standard input is
  non-readable; the pre-#667 job-control check had left it non-readable only by
  accident (the child sat in a background process group of the session's
  terminal, and a read was refused with `SIGTTIN`, or `EIO` once that signal is
  ignored). The visible change is to a program that opens the terminal
  *directly*: an interactive pager waiting for keys on `/dev/tty` now sees no
  controlling terminal.
  Two cases are outside this boundary. A standard output or error that is already
  the terminal keeps working from its inherited descriptor, which the read deny
  does not re-check, so a confined command that inherited a terminal on
  stdout/stderr could still read it; the confined launches set both to pipes, so
  none inherits a terminal descriptor. And a command launched without the
  isolation is not a boundary at all: it runs with the user's own privilege and,
  because the launcher `setsid()`s every child, it can re-open the run's terminal
  by path even though job control would otherwise have refused the read.
  Every standard input is either set to `null` or a pipe, or inherited; an
  inherited terminal stdin is the only case the `/dev/null` replacement changes.
  The confined launches are the model Bash and its `bash:verify` interval, the
  verifier/acceptance commands, and the runtime dependency setup; each sets its
  `stdout` and `stderr` to pipes (`src/tools/bash.rs`,
  `src/minimal_loop/verifier_env.rs`, `src/minimal_loop/dependency_setup.rs`).
  The non-confined launches are the workspace `git` state check, the `lsof` port
  lookups, the fetch, interaction, browser, pipeline, CLI-argv, and
  declarative-check probes, the community `esbuild` bundle, the dev-server start,
  and the backend availability probes. All of them run non-interactive commands
  with a non-terminal standard input or an inherited one, so the change is a
  non-readable stdin rather than a behavior change.
- Read confinement (Issue #657) denies reading the home secret locations
  (`.ssh`, `.aws`, `.gnupg`, `.netrc`, `.git-credentials`, `.npmrc`, `.pypirc`,
  `.docker/config.json`, `.kube`, `.config/gh`, `.config/gcloud`,
  `.commandagent/credentials.env`) and, on macOS,
  a workspace credential named by the #501 rule (`.env`, `.env.*`, `.envrc`,
  `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`, `.ssh`, `service-account*.json`,
  `*.private.key`, `*.private.pem`, `*.p12`, `*.pfx`); the three strict dotenv
  templates (`.env.example`, `.env.sample`, `.env.template`) stay readable. The
  list lives in one leaf module (`src/tools/os_sandbox/secret_locations.rs`) that
  both backends import. Denial is decided by name and path: it closes a
  credential reached through a non-secret symlink, a file named by an environment
  variable such as `BASH_ENV`, and a name an interpreter assembles at run time
  when that assembled name is itself a denied name. Seatbelt matches the resolved
  path, so a symlink to a credential is denied, and copying a credential fails
  because the source read is denied. It does not deny a new name: on macOS,
  renaming a credential inside the writable workspace leaves the credential
  readable under the new name, and renaming a parent directory can reach a
  credential denied by a path sequence. This is a documented limit (Issue #669).
  Issue #696 decided not to close it: closing it would need a
  `file-write-unlink` or `file-write*` deny on those names. A `file-write-unlink`
  deny stops unlink, rename, and atomic write (the rename-over step) but not new
  creation or overwrite; a `file-write*` deny also stops creation and overwrite.
  Both would break legitimate tasks that never spell the credential name in the
  command string, such as a script, a verifier or dependency-setup step, an
  atomic write, or `git checkout`/`git stash` creating or updating `.env` and
  similar files, so the sandbox rules stay unchanged. Instead, the Bash lexical
  guard (Issue #501) refuses a reference to a credential name before execution,
  including `mv .env x`, `cp .env x`, and `ln -s .env x`; the regression test is
  `bash_moving_copying_or_linking_a_credential_is_denied_before_execution` in
  `tests/bash_guard/issue501_sensitive_paths.rs`. The lexical guard is syntactic
  and can be bypassed by a dynamically assembled name or an indirect script, so
  the OS read sandbox remains the last layer and the macOS rename limit above
  still applies. `--sandbox required` refuses Bash, verifier, and dependency-setup
  commands with `bash_sandbox_unavailable` when the backend is unavailable; the
  default `auto` continues with lexical checks only in that case. The credentials
  denied by a path sequence (`.commandagent/credentials.env`, `.aws/credentials`,
  `.docker/config.json`, `.config/gcloud/application_default_credentials.json`,
  `.cargo/credentials.toml`, `.cargo/credentials`) can also be reached by
  renaming a parent directory; that limit is unchanged.
  - A secret reached from an off-list path through a bind mount, or through a
    hardlink created outside the isolation, is not denied on either OS. Creating
    such a hardlink inside the isolation is denied by the write sandbox.
  On Linux only the home secret locations are denied: a workspace credential is
  closed lexically for a named reference, and a non-secret symlink to it is not
  closed by the read layer (decision 4 of #502). The workspace credential is not
  denied by the Linux OS read layer at all, so the lexical guard is its only
  layer before and after a rename. Linux rewrites the deny list as
  a read-allow list rebuilt at each command's start, so a location created after
  a command starts is not readable inside that command; listing a directory the
  run did not allow fails by design: `ls /`, `ls $HOME`, and `echo $HOME/*` do
  not work (the home's siblings are allowed, but `/` and `$HOME` themselves are
  not listed). When a writable location (for example the workspace) is the home
  itself or an ancestor of a home secret, the write allow list already grants
  read on that secret's subtree, so the read layer cannot deny it; the status
  then records that the read isolation is not effective instead of claiming it is
  applied. An empty `HOME` is reported the same way.
- What remains lexical-only: every command run while the backend is
  unavailable. `--allow bash:verify` and `--offline` are lexical policies, so a
  command they admit can still start a script; only the sandbox (when applied)
  constrains that script's writes, home-secret reads, and, for `--offline`,
  network. The network a non-`--offline` run makes is unchanged (the lexical
  guard alone applies), and an `--offline` network layer is OS-enforced only
  when the backend is applied (see the `--offline` section above).
  - Runtime dependency setup now runs inside the sandbox (Issue #658): the
    Python `sh -c` (venv and `pip install -e .`, including `setup.py`) and the
    `npm install` are wrapped like the model Bash launches, so an install-time
    script cannot write outside the workspace. With `auto` and an unavailable
    backend the setup runs outside the sandbox as before and the
    `bash_sandbox_status` record says it is not applied; with `required` it fails
    honestly.
  - A hardlink that already exists in the workspace before the run and points at
    an inode outside the workspace can still be written through. Seatbelt decides
    by path, so it allows writing the workspace path even though the inode lives
    outside; the sandbox only denies *creating* a new hardlink to an outside
    inode. On Linux that creation needs Landlock ABI2 (kernel 5.19); on an older
    kernel the link is not closed and is named in the `bash_sandbox_status`
    reason.
- Backend availability is probed once at run start. On macOS the backend is
  Seatbelt through `sandbox-exec`; under a nested sandbox it reports `rc=71` and
  is unavailable. On Linux the backend is Landlock; it requires ABI1 (kernel
  5.13) and is unavailable below that, when Landlock is disabled, or when a
  seccomp filter denies the ruleset syscalls. Other platforms have no backend in
  this stage.
- `auto` continues with lexical checks only when the backend is unavailable,
  warns once at startup, and records `bash_sandbox_status` with `applied=false`
  and a reason. `required` instead fails Bash and verifier commands with
  `bash_sandbox_unavailable`. `off` keeps the previous behavior. None of them
  reports "sandboxed" when the sandbox was not applied. The read isolation is
  reported through the same event's `reason`: on both macOS and Linux it
  names the applied read isolation ("read isolation applied") or why it is not
  effective. If the Linux deny-list expansion would need more than 4096 allow
  rules, the whole home is denied for reading instead (the workspace, run
  temp directory, and caches stay readable through their write rules); the
  reason says the read isolation is not effective and the home is unreadable,
  so tools installed under the home will not run. If the closed-home
  expansion still exceeds the limit (the home's parent directories are
  crowded), the ruleset is built anyway and the reason says so; a rule count
  never removes the sandbox, and reads are never opened to the whole
  filesystem. When
  `auto` falls back to lexical checks after the run started (a per-command
  ruleset could not be built on Linux), `bash_sandbox_status` is emitted again
  with `applied=false` and the reason; the event name and fields are unchanged.
- The dependency caches (cargo registry/git/package-cache, npm, pip, Playwright
  browsers) stay writable so builds and tests work; they remain a contamination
  path outside the workspace. The list is per OS: `~/.cargo` and `~/.npm` on
  both, `~/Library/Caches/pip` and `~/Library/Caches/ms-playwright` on macOS
  only, `~/.cache/pip` and `~/.cache/ms-playwright` on Linux only, so Linux
  never gets a `Library/Caches` allowance. pnpm and yarn stores are not allowed
  in this stage. A cache is allowed only when it exists with the expected type
  and, with every symlink resolved, is a strict descendant of the resolved home
  that does not overlap a home secret location in either direction. The home
  itself, a secret, a secret's child, and a secret's ancestor (`~/.config` for
  `~/.config/gh`) are refused, as are a link to a location outside the home, a
  dangling link, and a file where a directory is expected (Issue #772). The
  `reason` counts the refused caches and names why. The decision is taken once,
  when the isolation is installed, and the backends receive the resolved path,
  so a cache name relinked later does not move the grant. That narrows the gap
  between check and use but does not close it: the grant stays on the location
  resolved at install time (Seatbelt matches by path, Landlock by directory
  inode), so a process outside the sandbox that renames or replaces the
  resolved directory or one of its parents afterwards can void or move the
  grant, and a cache that did not exist at install is not granted until the next
  install. No re-check happens per command. A hard link to a secret that was
  created outside the isolation before the install, and that sits inside an
  allowed cache (or the workspace), stays writable from inside the isolation: it
  is the same inode under a non-secret name. This holds since Issue #502 and is
  not new in #772. Read denial of the secret locations is separate and still
  applies. A `CARGO_HOME` outside the home (for example `/usr/local/cargo`) is
  not a cache: its registry and git directories are not allowed for writing,
  exactly as before #772.
- Attribute changes are a Linux limit (it predates Issue #772). Landlock has no
  access right for `chmod`, `chown`, or `utimes`, so on Linux a sandboxed
  command can change the mode, owner, or timestamps of a file it can reach by
  path, even where it may not write. The isolation still refuses writing,
  creating, removing, and renaming content outside the allowed locations; the
  macOS Seatbelt backend also refuses the attribute changes.
- Private-registry npm fails inside the isolation (Issue #669, a documented
  limit). The home npm config (`~/.npmrc`) is a read-denied secret, so an `npm`
  that needs a registry token from it fails, both in model Bash and in the
  runtime dependency install (Issue #658), and since #658 also in a run that is
  not `--offline`. On macOS a workspace `.npmrc` is also unreadable, so it fails the same way.
  This is the intended consequence of not letting Bash read the home
  `~/.npmrc`, not a regression; a value the user passes through the parent's
  `npm_config_*` environment variables is still inherited by the child.
  Workaround: install
  the dependencies outside the isolation (for example `npm ci` in a terminal
  with your own `~/.npmrc`) and then start the run.
- Toolchains installed outside `$HOME` (for example the official rust image
  with `RUSTUP_HOME=/usr/local/rustup` and `CARGO_HOME=/usr/local/cargo`) are
  found inside Bash: `RUSTUP_HOME` and `CARGO_HOME` are inherited by child
  processes from the parent environment. Inheriting them does not add any write
  permission, and the cache allowance is only under the home, so writes to the
  registry, git, and `.package-cache` under such a `CARGO_HOME` are denied.
  A `cargo` that downloads dependencies, and `cargo install`, fail; an offline
  build with no dependencies to fetch works.
- The cargo registry credentials are read-denied (Issue #695). `credentials.toml`
  and the legacy `credentials` under `~/.cargo` are in the home secret list on
  both macOS and Linux, and the lexical guard refuses the same names under any
  `.cargo` directory. When the parent's `CARGO_HOME` is an absolute path, the
  two files under it are denied as well, inside or outside the home (for
  example `/usr/local/cargo`). A relative `CARGO_HOME` is ignored. Because
  `cargo publish` and a private registry need that token, their authentication
  fails inside the isolation; run them outside the isolation when needed. The
  registry and git caches under `~/.cargo` stay readable and writable as
  before.

macOS `mktemp` ignores `TMPDIR` and targets the per-user temp directory, which
the sandbox denies. A `mktemp` inside the run temp directory (`mktemp -p
"$TMPDIR"` or a template under `$TMPDIR`) succeeds; a bare `mktemp` does not.
The applied write-probe record is under
`tests/corpus/apps/issue502-indirect-write/fixtures/macos-probe-results.md`; the
applied read-probe record is under
`tests/corpus/apps/issue502-indirect-read/fixtures/macos-probe-results.md`.

## Workflow Prevalidation

A `--workflow` run installs the OS sandbox once for the run workspace, then
derives and prevalidates origin reproducer candidates in the origin directory
(Issue #1030). Before any candidate runs, the installed sandbox is reconciled
with the origin workspace through the same `reconcile_workspace` path a workflow
child node uses. When the origin differs from the run workspace, the sandbox is
recorded as not applied with the existing different-workspace reason
(`bash_sandbox_status` with `applied=false`), and no candidate command runs
under the run workspace's policy: `auto` records the candidate as unavailable
without running it, and `required` refuses it with `bash_sandbox_unavailable`.
A refusal or a sandbox-denied write failure is not bound as a subject failure,
so it cannot become an origin reproducer binding. When the origin equals the
run workspace, the sandbox stays applied and prevalidation behavior, events,
and records are unchanged.

## Operator-Pinned Processes (`propose-artifacts`)

A profile tool with the `propose-artifacts` effect runs a process the operator pinned (Issues #974
and #982). It does not use the `--sandbox` backends above and has no `off` or `auto`: it runs only
under a strict isolation, and where that isolation is missing every entry refuses it as
`unavailable` before any provider call. The process gets its request on stdin and gives a
candidate on stdout; only the host writes, after checking the candidate. Details are in
`docs/dev/profile-tools.md`.

- macOS: a `deny default` Seatbelt policy through `sandbox-exec`.
- Linux (x86_64 and aarch64): new user, mount, network, IPC, and UTS namespaces; an empty
  read-only root holding only the pinned executable, its ELF interpreter and libraries (each
  an ELF object, bound at its real path, and only when that path lies in a system library
  directory or a pinned directory), the
  pinned directories, and three devices, with no `/proc`; Landlock (ABI 6 or later) allowing
  only reads of what is pinned, an exec of the executable and its interpreter, and a write to
  `/dev/null`, and scoped so that no signal and no abstract unix socket leaves the tool's
  domain; and a seccomp filter that refuses every socket, every new process, every call on
  another process (a call that names a pid passes only for 0 or the tool's own; `F_SETOWN` only
  to itself; no priority of a group or a user), and every namespace and mount call, answers
  `ENOSYS` above the highest number it names, and kills any other ABI. A probe runs the whole
  sequence before the first provider call, and a launch stopped at a step after it is
  `unavailable` with the step named. An Ubuntu with
  `kernel.apparmor_restrict_unprivileged_userns=1` (ubuntu-24.04's default), Docker's default
  seccomp profile, and a kernel below Landlock ABI 6 (ubuntu-22.04) are `unavailable`.
- Linux limits: no `/proc`, so runtimes that need it (some JVMs, Node's `process.memoryUsage()`)
  fail inside; no temporary directory, no `/etc/passwd`, and no name resolution; a pinned
  executable on a FUSE-like file system (for example Docker Desktop's shared folder) is refused at
  its exec, failing closed; the ELF interpreter could map any library the root holds, inside the
  same boundary; a call on another thread of the tool by its tid is refused; `sysinfo` values
  (uptime, load, memory), the parent's pid, and the metadata of the pinned paths stay visible.
- Windows and any other OS: `unavailable`.

## Child Process Environment

Bounded child processes start from `env_clear` and receive only a small
allowlist such as `PATH`, `HOME`, locale variables, `TERM`, `RUSTUP_HOME` and
`CARGO_HOME` (inherited from the parent only), selected Node/npm
settings, and explicit verifier/dev-server variables. Provider API keys and
unrelated parent environment variables must not be inherited by child commands.

On macOS and Linux, when the command line or the GUI server starts with a provider key in its
environment (a built-in key name or the selected `api_key_env`), it starts itself once more without
the key and keeps the value in memory only, so the process that goes on does not have it in its
exec-time environment. A start that cannot do this stops with an error; on Linux this needs `/proc`
and the program started directly from its own file. On Linux the start also sets
`dumpable = 0`, which stops a same-user, unprivileged reader from reading the process's
`/proc/<pid>/environ` and `/proc/<pid>/mem` and suppresses the process's core dump. A short interval
remains at the start before this is in place; it does not widen who can read the value or what they
can do. A privileged reader holding `CAP_SYS_PTRACE` (for example under `--privileged`) can
still read the memory, where the value is held, and a key left in the parent shell's environment
stays readable because the parent is a separate process.

## Symlink Policy

Write/Edit reject a symlink as the final target, re-check existing components
under the workspace root, and use no-follow open flags where the platform
supports them. Existing intermediate symlinks are allowed only when their
canonical target remains under the workspace root.

This narrows symlink escape risk but is not a complete kernel-level sandbox.
There remains a TOCTOU window on intermediate path components; hostile
workspaces require a separate containment layer.

## Credential Paths

Read, Glob, Grep, Write, and Edit refuse workspace credentials for every
`WorkspacePolicy` and independently of the metadata exception. `--yes` and
`--allow` do not lift this block; there is deliberately no opt-in to read
workspace credentials in this change.

- Denied names (ASCII case-insensitive, nested components included): `.env`,
  `.env.*`, `.envrc`, `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`,
  anything under `.ssh`, `.commandagent/credentials.env`, `.aws/credentials`,
  `.docker/config.json`,
  `.config/gcloud/application_default_credentials.json`, `service-account*.json`,
  `*.private.key`, `*.private.pem`, `*.p12`, and `*.pfx`.
- The only exceptions are the exact basenames `.env.example`, `.env.sample`, and
  `.env.template`. That exception applies to a template *file* only: a directory
  whose name is a template (for example `.env.example/`) is a protected parent,
  so its contents are denied and are pruned from the bounded broad Bash walk to
  match the shared predicate. `.env.example.local` and
  `.env.production.example` are refused, and a template name that is a symlink
  to a credential is refused through its canonical target. Ordinary `.pem`/`.key`
  files are not denied.
- The canonical target is always checked, not only when the final component is a
  symlink: a credential reached through a symlinked parent directory (for
  example `keys` -> `.ssh`, or `cfg` -> `.aws`) is refused for Read/Write/Edit
  and Grep, whether the request names the alias or the real path. A new target is
  judged by its canonical existing parent plus the created name.
- A path whose canonical target resolves outside the workspace root is refused
  with path confinement and is never followed: an explicit request fails, and a
  broad walk excludes it. A `None` credential verdict is never read as proof of
  containment.
- Broad Read directory listings, Glob, and Grep exclude credentials and
  out-of-root targets instead of leaking their names or contents; an explicitly
  named secret glob, including a compound path such as `.aws/credentials` or a
  symlink alias to a credential, is refused, and the broad exclusion is reported
  as a non-leaking workspace-policy notice so an empty or shorter result is not
  mistaken for "nothing exists".
- Bash refuses an explicit credential path before execution and before a general
  approval request. The bounded broad-grep/broad-find rewrites use the same
  case-insensitive name and compound rule (keeping the strict templates), and the
  caller-supplied command is scanned before that rewrite, so a command appended
  after a recognized broad prefix is still refused.
  The same refusal applies to a credential path named in text passed to a shell
  such as `sh -c` or `eval`. A tool that joins words and re-reads them (`eval`,
  `watch`, `parallel`, or a shell builtin) may over-reject a benign mention of a
  credential file name; this errs on the safe side and is not a bypass.
- Extension tool `WorkspacePath` arguments refuse credentials, and an unmediated
  directory `WorkspacePath` is refused because nested credentials cannot be
  guaranteed before the executor runs.
- Pack input reads and declarative command-check argv refuse credentials at
  registration and before spawn.

Because the refusal happens before any read, a rejected call returns an honest
refusal that contains no credential bytes or expansion value. This lexical layer
is not a claim that no arbitrary Bash program can read a secret: dynamic
variables, indirect scripts, encodings, hardlinks, copies, and TOCTOU are why the
OS read sandbox above also denies the home secret locations (and, on macOS,
workspace credentials) at the kernel; the remaining forms are tracked by #502.
Keep real secrets outside the agent workspace and edit the template files
instead.

## User-Wide Credentials Store

CommandAgent supports an opt-in user-wide store at
`~/.commandagent/credentials.env` (Issue #1358). If the file does not exist,
resolution falls back to the process environment. Credentials resolve as
process environment, then the store, then (for Gemini only, temporarily) the
workspace `.env` fallback for callers that keep it. The store is read once at
process start; editing it requires restarting CommandAgent, including the REPL
and the GUI server.

On Unix the loader walks from `$HOME` with `openat`/`fstatat` without following
symlinks. It requires `~/.commandagent` to be a real directory owned by the
current user with no group/world write bits (`mode & 0o022 == 0`) and
`credentials.env` to be a regular file owned by the current user, not a symlink,
with `mode & 0o077 == 0` and a single hard link; it also bounds the file to the
dotenv byte cap and requires UTF-8. Refusals report the path and reason only,
never values or key names. If `~/.commandagent` is a symlink or not a directory,
the store is ignored without being read and normal runs use the process
environment only; `--doctor` reports a warning. A refused store is a `Fail` in
`--doctor`.

The store is protected by four layers:

- OS read sandbox: `.commandagent/credentials.env` is in the shared home secret
  locations (macOS Seatbelt and Linux Landlock) and in the macOS workspace path
  sequence deny rule.
- Tool path guard: `path_rule` refuses the `.commandagent`/`credentials.env`
  sequence case-insensitively for Read/Write/Edit/Glob/Grep/Bash references, and
  the broad-walk exclusion expression contains the same path.
- Startup secret scrubbing: every non-empty value in the store, including custom
  `api_key_env` values and duplicate key lines, is registered in the bounded
  secret catalog before workspace `.env` values claim slots. A combined overflow
  or refused value fails closed: the CLI refuses startup, the GUI projects
  `Withheld` fixed text instead of content, and `--doctor` fails.
- Permission and symlink enforcement: the loader checks above reject symlinked,
  group/world-readable, non-regular, hard-linked, foreign-owned, oversized, or
  non-UTF-8 stores.

The GUI server does not copy store values into delegated child environments.
Delegated CLI children read the same store through their inherited `HOME` at
their own start. A key added to the store while the GUI server is running is
therefore known to newly started children but not to the GUI server's cached
projection catalog until the server restarts. The GUI LM Studio model discovery
still reads the process environment only. `scripts/setup.sh` writes the store
with mode `0600` and directory `0700` (or refuses unsafe existing paths and
symlinks) and no longer writes repository `.env`.

## Documented Limits Carried Over from #697

These limits were accepted in the #697 review and are recorded here beside the
rest of the security model.

- File-descriptor exhaustion hides a downgrade event. When the process has no
  file descriptor left to open the events file, the downgrade
  `bash_sandbox_status` event cannot be recorded and the writer reports only a
  warning. The downgrade and the `required` refusal still take effect; a missing
  event is not treated as success.
- macOS has no after-startup downgrade path. The startup probe decides whether
  Seatbelt is available. After the run starts, a `sandbox-exec` failure is not
  retried without isolation in `auto` mode (the Linux per-command ruleset
  failure path has a downgrade; macOS does not); the command fails instead.
- Linux rebuilds the read-allow list for each command. If the home's entries
  change during the run so the expansion exceeds the 4096-rule limit, the
  command runs with the whole home closed (stricter than the run-start record),
  and no new `bash_sandbox_status` event is emitted to correct the earlier
  reason.
- The lexical working-directory guard treats any word naming `CDPATH` as a
  variable reference, even when it is only an argument to a display command,
  and marks working-directory resolution undecidable regardless of whether the
  command contains a working-directory change. With that mark, relative write
  targets and relative read candidates that carry a directory separator are
  refused; the `/`-less relative-word check is the part that additionally
  requires a working-directory change or glob destination. The spawned shell
  removes `CDPATH` from its environment, but the lexical guard keeps this
  conservative behaviour.
- Provider HTTP connections are not reused. Every provider call runs on a fresh
  Tokio runtime (`HttpCall::new`). The OpenAI, Gemini, Ollama, and LM Studio
  (openai-compatible) clients are built once and reused through `boxed_clone`,
  but each is built with idle connection pooling disabled
  (`pool_max_idle_per_host(0)`), as is the wallet's no-redirect client.
  SystemOne builds a fresh client inside each call, and a single-shot review
  clone replaces its client for that call. A request therefore opens a new TCP
  connection (and TLS for HTTPS endpoints) instead of reusing a keep-alive
  connection. Real-provider latency was not measured; revisit if the delay is
  material.
- The lexical cargo-credential rule is narrower than the OS read layer. It
  matches only a literal `.cargo` component immediately followed by
  `credentials.toml` or `credentials`. A credential reached through an
  environment-expanded cargo home, an absolute cargo home whose directory is
  not named `.cargo`, or a bare credential filename read after changing into
  that cargo home's directory passes the lexical layer. When an OS sandbox
  backend is applied, the OS read layer still denies the two credential files
  under the home's `.cargo` and under an absolute `CARGO_HOME` inherited from
  the parent environment; without an applied backend the lexical layer is the
  only layer. A workspace `.cargo` is not covered by the Linux OS read layer at
  all (see the read-confinement section above).
- Cargo credentials outside those files are not covered. A registry token kept
  in the registry section of Cargo's `config.toml`, and the output of a
  configured credential-process helper, are outside the #695 scope and are not
  part of the cargo credential deny list.
- Linux expands a cargo directory that contains the denied credential files
  into per-entry read rules: the home's `.cargo` directory and an absolute
  `CARGO_HOME` inherited from the parent environment. An entry created directly
  in either directory after a command's ruleset is built is not readable in
  that command. A confined child cannot write there, so this safe-side
  difference matters only when an outside process creates the entry during the
  command.
- Cache refusal notes are recomputed. Write grants are fixed at install time,
  but building the status reason resolves the caches again. If the filesystem
  changes after install, the reported reason can disagree with the actual grant;
  this is a reporting limit only.

## Masking of Registered Values

Registered values are masked in tool output (Read, Grep, Bash) and in run reports.

- A credential-named value — and any value whose origin cannot be told apart from a credential — is
  masked both in full and by a contiguous fragment of 16 or more characters.
- An ordinary (non-credential) value — a `host:port`, a file path, a model name, or plain prose — is
  masked only as a whole value, so an ordinary source line such as `http://localhost:3000` stays
  readable and editable even when a similar value is registered. In a URL, the userinfo and the query,
  and a random-looking key segment of the path, are masked where they run to 16 or more characters;
  the scheme, host, and port are not. A scheme-less URL such as `github.com/owner/repo` is treated as
  a URL.
- A value shorter than 8 characters is not registered, and a credential configured with a value that
  short is refused at startup rather than run unprotected. A value of 16 characters or fewer, and a
  fragment shorter than 16 characters, is not masked on a partial appearance; the whole value is still
  masked.
- A short or ambiguous plain value — a lowercase passphrase with digits, or a lowercase secret inside
  a path — reads like an ordinary value and is not masked by fragment. Register such a secret under a
  credential-like name so its partial appearances are masked too.
- Output that encodes or reorders a registered value (for example through `base64` or `rev`) is not
  masked; neither a whole-value nor a contiguous-fragment match sees it.
- `Grep` matches against the original line and masks only the displayed output, so a match that hits or
  misses can reveal a value gradually. A whole-file write can place the mask marker into the source in
  place of a matched value.
- In the summary and gate display only, an ordinary value's fragment may also be masked, because that
  display does not carry the value's type; this does not affect what a model reads through Read, Grep,
  or Bash.

## Run Report Redaction Limits

Run reports (`summary.md`, the Gate 3/Gate 4 transcript, and its display) mask
registered values with the run's exact-value catalog, including report-only
pieces split around a label separator. Beyond the exact-value catalog,
credential-named values are also masked by contiguous fragments of 16 or more
characters, as described under “Masking of Registered Values” above. The
following limits remain (Issue #1079):

- A registered value that includes free text before or after the value itself
  is masked as that whole string. The value-alone form that appears elsewhere is
  also masked when it is a contiguous run of 16 or more characters of a
  credential-named value; a shorter value-alone form remains, and one from an
  ordinary value may remain.
- When a registered value begins or ends partway through a word, the part of
  the word that still appears inside another unrelated value remains.
- Two whole-match behaviors change the report's shape without leaking: a match
  by the report catalog that spans a heading or label masks that heading or
  label together with the value, so the shape breaks locally; the last check
  that masks the whole document keeps the headings and labels and replaces
  every value with a marker.

## Backlog

- OS sandbox, remaining stage of #502: network and dependency-install isolation.
  Stage 1a (macOS Seatbelt write confinement and the shared leaf module), stage
  1b (Linux Landlock write confinement), and stage 2 (home-credential read
  confinement on both backends, Issue #657) are implemented here; the same leaf
  module is the seam the later stage extends.
- Container-sandboxed execution track: run Bash/verifier commands inside a
  per-workspace container or equivalent OS sandbox with a mounted workspace,
  minimal environment, and explicit network policy. Superseded in part by the
  #502 staging above; kept as the alternative with a fully mounted root.

## Supported Versions

Security fixes ship only in the latest patch release of the `0.1.x` line. Older
releases do not receive security fixes, so upgrade to the latest `0.1.x` patch to
receive them.

## Reporting a Vulnerability

Do not report a suspected vulnerability in a public GitHub issue, pull request,
or discussion. Report it privately instead.

Use GitHub Private Vulnerability Reporting (Security tab's Report a vulnerability) to send the report.

Include the affected version, the steps to reproduce the issue, and the impact
you believe it has. We aim to acknowledge a new report within 7 days.
