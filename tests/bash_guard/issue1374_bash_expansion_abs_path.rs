#![cfg(unix)]

//! Issue #1374: the v5 expansion-plus-slash rule and its regression corpus.
//!
//! The fixture holds the blocker inputs and the accepted known-limit rows. They
//! are driven through the public Bash path confinement predicate.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::path_confinement_rejection;
use serde::Deserialize;

const FIXTURE: &str = "tests/corpus/apps/bash-expansion-abs-path/fixtures/cases.jsonl";
const UNVERIFIABLE_REASON: &str =
    "is a read argument whose expanded value cannot be proven to remain in the workspace";

const INTEGER_SPECIAL_VARIABLES: [&str; 30] = [
    "SECONDS",
    "RANDOM",
    "LINENO",
    "BASH_SUBSHELL",
    "HISTCMD",
    "EPOCHSECONDS",
    "EPOCHREALTIME",
    "SRANDOM",
    "BASHPID",
    "COLUMNS",
    "LINES",
    "OPTIND",
    "OPTERR",
    "SHLVL",
    "UID",
    "EUID",
    "PPID",
    "COMP_CWORD",
    "COMP_KEY",
    "COMP_POINT",
    "COMP_TYPE",
    "FUNCNEST",
    "HISTFILESIZE",
    "HISTSIZE",
    "MAILCHECK",
    "TMOUT",
    "READLINE_POINT",
    "BASH_XTRACEFD",
    "BASH_COMPAT",
    "PROMPT_DIRTRIM",
];

#[derive(Deserialize)]
struct Case {
    id: String,
    command: String,
    expect: String,
    #[serde(default)]
    known_limit: bool,
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    std::fs::write(root.join("src/f"), "x").unwrap();
    std::fs::write(root.join("src/source"), "x").unwrap();
    std::fs::write(root.join("sub/f"), "x").unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

fn expand_workspace(command: &str, root: &Path) -> String {
    command.replace("<WS>", &root.to_string_lossy())
}

#[test]
fn expansion_abs_path_regression_corpus_matches_the_predicate() {
    let fixture = fixture();
    let root = &fixture.root;
    let text = std::fs::read_to_string(FIXTURE).expect("read issue #1374 fixture");
    let mut seen = 0usize;
    let mut known_limit_allowed = 0usize;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let case: Case = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("invalid case {line:?}: {error}"));
        seen += 1;
        let command = expand_workspace(&case.command, root);
        let rejection = path_confinement_rejection(&command, root);
        match case.expect.as_str() {
            "reject" => assert!(
                rejection.is_some(),
                "{}: expected rejection: {command:?}",
                case.id
            ),
            "allow" => {
                assert!(
                    rejection.is_none(),
                    "{}: expected allow: {command:?}; got {rejection:?}",
                    case.id
                );
                if case.known_limit {
                    known_limit_allowed += 1;
                }
            }
            other => panic!("{}: unknown expectation {other:?}", case.id),
        }
    }
    assert!(seen >= 80, "the regression table is too small: {seen}");
    assert_eq!(
        known_limit_allowed, 18,
        "the known-limit allow rows must stay pinned"
    );
}

#[test]
fn case_c_rejection_message_offers_accepted_examples() {
    let fixture = fixture();
    let root = &fixture.root;
    let rejection = path_confinement_rejection("echo $HOME src/{a,b}/file", root)
        .expect("expected case C rejection");
    assert_eq!(rejection.operation, "path reference");
    assert!(
        rejection.reason.contains(UNVERIFIABLE_REASON),
        "the existing reason vocabulary must stay: {}",
        rejection.reason
    );
    assert!(
        rejection
            .message
            .starts_with("bash_path_confinement_error: "),
        "{}",
        rejection.message
    );
    assert!(
        rejection.message.contains("./scripts/x.sh"),
        "{}",
        rejection.message
    );
    assert!(rejection.message.contains("brace"), "{}", rejection.message);
    assert!(
        rejection.message.contains("single quotes"),
        "{}",
        rejection.message
    );
    assert_eq!(
        rejection.message.matches("workspace-relative path").count(),
        1,
        "the rejection carries its guidance once: {}",
        rejection.message
    );
    assert!(
        !rejection.message.contains("workspace相対で再実行せよ"),
        "the case C message must not repeat the standard retry guidance: {}",
        rejection.message
    );
    for accepted in [
        "./scripts/x.sh",
        "touch src/a.txt src/b.txt",
        "cat 'src/a/b'",
    ] {
        assert!(
            path_confinement_rejection(accepted, root).is_none(),
            "expected accepted example: {accepted:?}"
        );
    }
}

#[test]
fn nested_shell_dot_and_source_argument_boundaries() {
    let fixture = fixture();
    let root = &fixture.root;

    for accepted in [
        "cat src/f .",
        "cat src/f . | cat",
        "cat src/f . || true",
        "cat src/f . && true",
        "cat src/f . ; true",
        "cat src/f . &",
        "(cat src/f .)",
        "cat src/f .\n",
        "cat src/f && .",
        "cat src/f source",
        "cat src/f source | cat",
        "cat src/f source || true",
        "cat src/f source && true",
        "cat src/f source ; true",
        "cat src/f source &",
        "(cat src/f source)",
        "cat src/f source\n",
        "cat src/f && ls src/.",
        "cat src/f && ls src/source",
    ] {
        assert!(
            path_confinement_rejection(accepted, root).is_none(),
            "expected allow for dot/source boundary: {accepted:?}"
        );
    }

    for rejected in [
        "cat src/f && . file",
        "cat src/f && . \"$x\"",
        "cat src/f && . <(echo x)",
        "cat src/f && . -- file",
        "cat src/f && . --",
        "cat src/f && source file",
        "cat src/f && source \"$x\"",
        "cat src/f && source <(echo x)",
    ] {
        assert!(
            path_confinement_rejection(rejected, root).is_some(),
            "expected reject for dot/source argument: {rejected:?}"
        );
    }

    for shell in [
        "sh", "bash", "zsh", "dash", "ksh", "mksh", "ash", "fish", "csh", "tcsh", "eval",
    ] {
        for command in [
            format!("cat src/f && {shell}"),
            format!("cat src/f && /bin/{shell}"),
        ] {
            assert!(
                path_confinement_rejection(&command, root).is_some(),
                "expected reject for nested shell word: {command:?}"
            );
        }
    }
}

#[test]
fn quote_removed_alias_whitespace_and_frame_regressions_stay_rejected() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        r#"'.' /tmp/x /usr/lib:/outside/secret"#,
        r#""." /tmp/x /usr/lib:/outside/secret"#,
        r#"\. /tmp/x /usr/lib:/outside/secret"#,
        r#"''. /tmp/x /usr/lib:/outside/secret"#,
        "\"\".\"\" /tmp/x /usr/lib:/outside/secret",
        r#"'source' /tmp/x /usr/lib:/outside/secret"#,
        r#"so''urce /tmp/x /usr/lib:/outside/secret"#,
        r#"'sh' -c "echo /usr/lib;/outside/bin""#,
        r#""bash" -c "echo /usr/lib&&/outside/bin""#,
        r#"\sh -c "PATH=/usr/bin:/outside/bin evil""#,
        r#"/bin/'sh' -c "echo /usr/lib;/outside/bin""#,
        r#"'eval' "echo /usr/lib;/outside/bin""#,
        "'sh' <<'EOF'\necho /usr/lib;/outside/bin\nEOF",
        "shopt -s expand_aliases\nalias x=.\nx /tmp/x /usr/lib:/outside/secret",
        "shopt -s expand_aliases\nalias x=sh\nx -c \"echo /usr/lib;/outside/bin\"",
        "alias x=sh\nx -c \"echo /usr/lib;/outside/bin\"",
        ". \u{3000}; echo /usr/lib:/outside/secret",
        "source \u{00a0}; echo /usr/lib:/outside/secret",
        "found $HOME /usr/lib:/outside/secret can't",
        "echo ${X#a{b} /usr/lib:/outside/secret",
        "echo \"${X:-'}\" /usr/lib:/outside/secret",
        r#"echo "$(case x in x) echo "'" ;; esac)" /usr/lib:/outside/secret"#,
        "echo \"${X:-'}\" /usr/lib:/outside/secret \"${Y:-'}\"",
        r#"echo `echo \\'` /usr/lib:/outside/secret `echo \\'`"#,
        r#"echo `unclosed"#,
        ". /tmp/x /usr/lib:/outside/secret",
        "source /tmp/x /usr/lib:/outside/secret",
        "alias x=.\nx /tmp/x /usr/lib:/outside/secret",
        "builtin -- . /tmp/x /usr/lib:/outside/secret",
        "time -p . /tmp/x /usr/lib:/outside/secret",
        "case x in x) . /tmp/x /usr/lib:/outside/secret ;; esac",
        "2>/dev/null . /tmp/x /usr/lib:/outside/secret",
        "f() { . /tmp/x /usr/lib:/outside/secret; }; f",
        "coproc . /tmp/x /usr/lib:/outside/secret",
        "echo $HOME ../../../secret",
        "echo $HOME ../out-/secret",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected reject for fix2 regression: {command:?}"
        );
    }
}

#[test]
fn quoted_shell_word_anywhere_counts_when_a_slash_is_present() {
    let fixture = fixture();
    let root = &fixture.root;
    assert!(
        path_confinement_rejection("echo 'sh' f", root).is_none(),
        "a command with no slash is not refused by the case C rule"
    );
    assert!(
        path_confinement_rejection("echo 'sh' f /outside", root).is_some(),
        "a quoted shell word counts regardless of its command position"
    );
}

#[test]
fn command_position_redirect_and_scanner_regressions_stay_rejected() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "A= 'sh' -c \"echo /usr/lib;/outside/bin\"",
        "A=\"\" 'eval' \"echo /usr/lib;/outside/bin\"",
        "A+=1 \"bash\" -c \"echo /usr/lib&&/outside/bin\"",
        "A=$? 'sh' -c \"echo /usr/lib;/outside/bin\"",
        "env -u X 'sh' -c \"echo /usr/lib;/outside/bin\"",
        "nice -n 1 'sh' -c \"echo /usr/lib;/outside/bin\"",
        "exec -a x 'sh' -c \"echo /usr/lib;/outside/bin\"",
        "timeout 10 'sh' -c \"echo /usr/lib;/outside/bin\"",
        "function f { 'sh' -c \"echo /usr/lib;/outside/bin\"; }; f",
        "coproc p { 'sh' -c \"echo /usr/lib;/outside/bin\"; }",
        r#"find src -exec 'sh' -c "echo /usr/lib;/outside/bin" \;"#,
        "shopt -sq expand_aliases\nA= 'alias' x='sh -c'\nx \"echo /usr/lib;/outside/bin\"",
        "shopt -sq expand_aliases\nfunction f { 'alias' x='. '; }; f\nx /tmp/x /usr/lib:/outside/secret",
        "shopt -sq expand_aliases\ndeclare 'BASH_ALIASES[x]=sh -c'\nx \"echo /usr/lib;/outside/bin\"",
        "shopt -s expand_aliases\nX=1 /usr/lib:/outside/secret",
        "declare 'BASH_ALIASES[x]=sh -c'\nX=1 /usr/lib:/outside/secret",
        ". &>/dev/null /tmp/x /usr/lib:/outside/secret",
        "source &>/dev/null /tmp/x /usr/lib:/outside/secret",
        ".&>/dev/null /tmp/x /usr/lib:/outside/secret",
        ". &>>/dev/null /tmp/x /usr/lib:/outside/secret",
        "cat src/f && . &>/dev/null /tmp/x",
        "echo ${X:-$'\\''} /usr/lib:/outside/secret",
        r#"echo "$(case x in x) echo esac ;; y) echo "'" ;; esac)" /usr/lib:/outside/secret"#,
        r#"echo "$(case x in 'esac') echo "'" ;; esac)" /usr/lib:/outside/secret"#,
        r#"echo "$(function f { case x in x) echo "'" ;; esac; }; f)" /usr/lib:/outside/secret"#,
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected reject for fix3 regression: {command:?}"
        );
    }
}

#[test]
fn fix4_frame_boundary_and_typed_word_regressions_stay_rejected() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        r#"echo "${X:-"a"$(case x in x) echo } "'" ;; esac)}" /usr/lib:/outside/secret \'"#,
        r#"echo "${X:-"a"$(case x in x) echo } "'" ;; esac)}" /usr/lib:/outside/secret "${Y:-"a"$(case x in x) echo } "'" ;; esac)}""#,
        r#"echo `echo "${X:-"a"$(case x in x) echo } "'" ;; esac)}"` /usr/lib:/outside/secret"#,
        r#"echo `echo "${X:-'a'$(case x in x) echo } "'" ;; esac)}"` /usr/lib:/outside/secret"#,
        r#"echo `echo "${X:-$'a'$(case x in x) echo } "'" ;; esac)}"` /usr/lib:/outside/secret"#,
        "set -o posix\ndeclare -n r=BASH_ALIASES\nprintf -v 'r[x]' 'sh -c'\nx \"echo /usr/lib;/outside/bin\"",
        "set -o posix\ndeclare -n r=BASH_ALIASES\nprintf -v 'r[x]' '. /tmp/x'\nx \"echo /usr/lib;/outside/bin\"",
        "trap \"echo /usr/lib;/outside/bin\" EXIT",
        "trap \". /tmp/x /usr/lib:/outside/secret\" EXIT",
        "export -f f /usr/lib:/outside/secret",
        "mapfile -t a /usr/lib:/outside/secret",
        "enable x /usr/lib:/outside/secret",
        "unalias x /usr/lib:/outside/secret",
        "readonly x=/usr/lib:/outside/secret",
        "local x=/usr/lib:/outside/secret",
        "echo BASH_CMDS /usr/lib:/outside/secret",
        "BASH_ENV=/tmp/x /usr/lib:/outside/secret",
        "ENV=/tmp/x /usr/lib:/outside/secret",
        "PROMPT_COMMAND=echo /usr/lib:/outside/secret",
        "echo x=ENV /usr/lib:/outside/secret",
        "echo PATH=/tmp:ENV /usr/lib:/outside/secret",
        "shopt -o posix /usr/lib:/outside/secret",
        "set +o posix /usr/lib:/outside/secret",
        "set -o pipefail /usr/lib:/outside/secret",
        "set +o nounset /usr/lib:/outside/secret",
        "set -- posix /usr/lib:/outside/secret",
        "echo r=BASH_CMDS /usr/lib:/outside/secret",
        "echo r=PROMPT_COMMAND /usr/lib:/outside/secret",
        "printf -v x=y /usr/lib:/outside/secret",
        "eval /usr/lib:/outside/secret",
        "shopt -s extglob /usr/lib:/outside/secret",
        "readarray a /usr/lib:/outside/secret",
        "declare x=/usr/lib:/outside/secret",
        "typeset x=/usr/lib:/outside/secret",
        "alias x=sh /usr/lib:/outside/secret",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected reject for fix4 regression: {command:?}"
        );
    }
    for accepted in [
        "cat src/read_guard.rs",
        "cat src/trap.rs",
        "cat commands/x.md",
        "printf '%s' x /usr/lib:/outside/secret",
        "set -e x /usr/lib:/opt/x",
        "export FOO=bar /usr/lib:/opt/x",
        "echo posix /usr/lib:/outside/secret",
    ] {
        assert!(
            path_confinement_rejection(accepted, root).is_none(),
            "expected no builtin substring match: {accepted:?}"
        );
    }
}

#[test]
fn fix5_non_executing_words_and_empty_trap_actions() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "command -v x /usr/lib:/opt/x",
        "command -v x src/f",
        "builtin echo /usr/lib:/opt/x",
        "builtin cd ./src",
        "exec /usr/lib:/opt/x",
        "exec echo src/f",
        "coproc x /usr/lib:/opt/x",
        "coproc echo src/f",
        "export FOO=bar /usr/lib:/opt/x",
        "trap '' TERM; echo /usr/lib:/opt/x",
        "trap \"\" TERM; echo /usr/lib:/opt/x",
        "trap - TERM; echo /usr/lib:/opt/x",
        "trap -- - TERM; echo /usr/lib:/opt/x",
        "trap -- '' TERM; echo /usr/lib:/opt/x",
        "trap -p; echo /usr/lib:/opt/x",
        "trap -l; echo /usr/lib:/opt/x",
        "trap -p TERM; echo /usr/lib:/opt/x",
        "trap -lp; echo /usr/lib:/opt/x",
        "trap '' TERM; trap '' INT; echo /usr/lib:/opt/x",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "expected no E rejection for non-evaluating word/trap: {command:?}"
        );
    }
    for command in [
        "trap \"echo /usr/lib;/outside/bin\" EXIT",
        "trap ''cat EXIT; echo /usr/lib:/outside/secret",
        "trap \"\"TERM EXIT /usr/lib:/outside/secret",
        "trap -- \"echo /usr/lib;/outside/bin\" EXIT",
        "tr''ap \"echo /usr/lib;/outside/bin\" EXIT",
        "x=trap; echo /usr/lib:/outside/secret",
        "trap '' TERM; trap \"echo src/f\" EXIT",
        "trap '' TERM && trap \"echo src/f\" EXIT",
        "trap '' TERM || trap \"echo src/f\" EXIT",
        "trap '' TERM | trap \"echo src/f\" EXIT",
        "trap '' TERM\ntrap \"echo src/f\" EXIT",
        "trap '' TERM; echo src/f; trap \"echo src/f\" EXIT",
        "f() { local -a a='([0]=x)'; }; f /usr/lib:/outside/secret",
        "readonly -a a='([0]=x)'; echo /usr/lib:/outside/secret",
        "mapfile -t a /usr/lib:/outside/secret",
        "readarray a /usr/lib:/outside/secret",
        "export -f f /usr/lib:/outside/secret",
        "export FOO=/usr/lib:/outside/secret",
        "builtin cd /usr/lib:/outside/secret",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected rejection for E or other rules: {command:?}"
        );
    }
}

#[test]
fn fix6_trap_signal_token_charset_is_rejected() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "trap '' '-x' src/f",
        "trap '' ''x src/f",
        "trap '' -x src/f",
        "trap '' TERM~ src/f",
        "trap '' TERM* src/f",
        "trap '' TERM\\$x src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected rejection for non-plain signal token: {command:?}"
        );
    }
}

#[test]
fn fix6_trap_simple_command_and_arithmetic_subscript_rules() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "trap '' TERM <&0 src/f",
        "trap '' TERM >&2 src/f",
        "trap '' TERM >&- src/f",
        "trap '' TERM &>/dev/null src/f",
        "trap '' TERM >- src/f",
        "trap '' TERM >-p src/f",
        "trap '' TERM >-a src/f",
        "trap '' TERM >trap src/f",
        "trap '' TERM &>/dev/null",
        "trap '-x' TERM src/f",
        "trap ''x TERM src/f",
        "trap ''x/src/f TERM",
        "trap -x TERM src/f",
        "trap '' '-x' src/f",
        "trap '' ''x src/f",
        "trap '' -x src/f",
        "trap -- -p TERM src/f",
        "trap -- src/f",
        "trap -p '' src/f",
        "trap '' TERM~ src/f",
        "trap '' TERM* src/f",
        "trap '' TERM\\$x src/f",
        "trap '' TERM; trap 'echo x' EXIT src/f",
        "trap '' TERM && trap ''x TERM src/f",
        "trap; echo /usr/lib:/outside/secret",
        "tr''ap '' TERM; echo src/f",
        "read x /usr/lib:/outside/secret",
        "read -r line src/f",
        r#"echo "a[\$(id)]" src/f"#,
        r#"echo 'a[$(id)]' src/f"#,
        r#"echo "a[\`id\`]" src/f"#,
        r#"printf '%s' 'a[$x]' src/f"#,
        r#"echo "a[1+$x]" src/f"#,
        r#"test 'x=\$(id)' -eq 1 src/f"#,
        r#"let 'x=\$(id)' src/f"#,
        r#"let 'x=\`id\`' src/f"#,
        "let x=1 src/f",
        "unset x src/f",
        "unset 'a[x]' src/f",
        "compgen -C true src/f",
        "compgen -W x src/f",
        "[[ 1 -eq 1 ]] src/f",
        "[[ x ]] src/f",
        "(( 1 + 1 )) src/f",
        "for ((i=0;i<1;i++)); do :; done src/f",
        "test 1 -eq 1 src/f",
        "[ 1 -ne 2 ] src/f",
        "printf -vNAME x src/f",
        "printf -v\"name[x]\" x src/f",
        "printf -vx_1 x src/f",
        "declare -i x=y src/f",
        "local -i x=y src/f",
        "typeset -i x=y src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected rejection for fix6 rule: {command:?}"
        );
    }
    for command in [
        "test x = y src/f",
        "[ x = y ] src/f",
        "echo a[id] src/f",
        // Issue #1675: `read` is a part of a path here, not the builtin.
        "echo x/read /usr/lib:/outside/secret",
        "echo tmux[[1]] src/f",
        "printf '%s' x src/f",
        "trap '' TERM; echo src/f",
        "trap \"\" TERM; echo src/f",
        "trap - TERM; echo src/f",
        "trap -- '' TERM; echo src/f",
        "trap -- - TERM; echo src/f",
        "trap -p; echo src/f",
        "trap -l; echo src/f",
        "trap -lp; echo src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "expected allow for fix6 non-matching form: {command:?}"
        );
    }
}

#[test]
fn fix7_payload_creation_rules_reject_escaped_shell_syntax() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        r#"echo \$(id); echo src/f"#,
        r#"echo "\$(id)"; echo src/f"#,
        r#"echo \`id\`; echo src/f"#,
        r#"echo "\`id\`"; echo src/f"#,
        r#"echo $'\$(id)'; echo src/f"#,
        r#"echo $'\`id\`'; echo src/f"#,
        r#"echo ${X:-"\$(id)"}; echo src/f"#,
        r#"echo ${X:-"\`id\`"}; echo src/f"#,
        r#"echo ${X:-\$(id)}; echo src/f"#,
        r#"echo ${X:-\`id\`}; echo src/f"#,
        r#"x="\$(id)"; echo src/f"#,
        r#"x="\`id\`"; echo src/f"#,
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected escaped payload rejection: {command:?}"
        );
    }
}

#[test]
fn fix7_single_quote_escaped_text_is_known_limit() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        r#"echo '\$(id)'; echo src/f"#,
        r#"echo '\`id\`'; echo src/f"#,
        r#"echo '\$(id)/src/f'"#,
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "single-quoted escaped text stays a known limit: {command:?}"
        );
    }
}

#[test]
fn fix7_evaluation_side_rules_reject_without_payload() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "a[x]=1; echo src/f",
        "a[x]+=1; echo src/f",
        "a=([x]=1); echo src/f",
        "a['x']=1; echo src/f",
        "a[0][1]=2; echo src/f",
        "test -v 'a[x]'; echo src/f",
        "[ -v \"a[x]\" ]; echo src/f",
        "test -v name; echo src/f",
        "[ -v name ]; echo src/f",
        "[[ -v 'a[x]' ]]; echo src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected evaluation-side rejection: {command:?}"
        );
    }
    for name in INTEGER_SPECIAL_VARIABLES {
        for command in [
            format!("{name}=1; echo src/f"),
            format!("{name}+=1; echo src/f"),
        ] {
            assert!(
                path_confinement_rejection(&command, root).is_some(),
                "expected integer special variable rejection: {command:?}"
            );
        }
    }
    for command in ["a[x]; echo src/f", "test -vx 'a[x]'; echo src/f"] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "expected non-matching form allow: {command:?}"
        );
    }
}

#[test]
fn fix7_r5_payload_inputs_stay_rejected() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        r#"x="\$(id)"; a[x]=1; echo src/f"#,
        r#"x="\`id\`"; a[x]=1; echo src/f"#,
        r#"x="\$(id)"; a[x]+=1; echo src/f"#,
        r#"x="\`id\`"; a[x]+=1; echo src/f"#,
        r#"x="\$(id)"; a=([x]=1); echo src/f"#,
        r#"x="\`id\`"; a=([x]=1); echo src/f"#,
        r#"a["\$(id)"]=1; echo src/f"#,
        r#"a["\`id\`"]=1; echo src/f"#,
        r#"test -v "a[\$(id)]"; echo src/f"#,
        r#"test -v "a[\`id\`]"; echo src/f"#,
        r#"[ -v "a[\$(id)]" ]; echo src/f"#,
        r#"[ -v "a[\`id\`]" ]; echo src/f"#,
        r#"[[ -v "a[\$(id)]" ]]; echo src/f"#,
        r#"[[ -v "a[\`id\`]" ]]; echo src/f"#,
        r#"x="\$(id)"; test -v "a[$x]"; echo src/f"#,
        r#"x="\`id\`"; test -v "a[$x]"; echo src/f"#,
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected r5 payload rejection: {command:?}"
        );
    }
    for name in INTEGER_SPECIAL_VARIABLES {
        for command in [
            format!(r#"{name}="\$(id)"; echo src/f"#),
            format!(r#"{name}="\`id\`"; echo src/f"#),
        ] {
            assert!(
                path_confinement_rejection(&command, root).is_some(),
                "expected r5 integer payload rejection: {command:?}"
            );
        }
    }
}

#[test]
fn fix8_rule_inputs_and_b2_inputs_stay_rejected() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "x='a;b'; echo src/f",
        "x='a&b'; echo src/f",
        "x='a|b'; echo src/f",
        "x='a(b)'; echo src/f",
        "x='a<b'; echo src/f",
        "x='a>b'; echo src/f",
        "x='a`b'; echo src/f",
        "x='a$b'; echo src/f",
        r#"x='a\b'; echo src/f"#,
        "x='a\nb'; echo src/f",
        "export FOO='a;b'; echo src/f",
        "env FOO='a;b' echo src/f",
        "FOO='a;b' echo src/f",
        "declare FOO='a;b'; echo src/f",
        "PATH=/usr/bin:/outside/secret evil",
        "export PATH=/usr/bin:/outside/secret; evil",
        "env PATH=/usr/bin:/outside/secret evil",
        "PYTHONPATH=/usr/lib:/outside/secret/py python3 -c 'import evilmod'",
        "GIT_EDITOR=\"echo /usr/lib;/outside/secret/bin\" git config --global -e",
        "a=(1); echo src/f",
        "a+=(1); echo src/f",
        "PS4=( '$' ); echo src/f",
        "a=([ x ]=1); echo src/f",
        "getopts x RANDOM -x; echo src/f",
        "for SECONDS in 'a;b'; do :; done; echo src/f",
        "for RANDOM in 'a;b'; do :; done; echo src/f",
        "for HISTCMD in 'a;b'; do :; done; echo src/f",
        "select RANDOM in 'a;b'; do break; done; echo src/f",
        "for 'a;b' in x; do :; done; echo src/f",
        "select 'a;b' in x; do break; done; echo src/f",
        "a[ x ]=1; echo src/f",
        "a[0 + x]=1; echo src/f",
        "a[ x ]+=1; echo src/f",
        "a[\nx]=1; echo src/f",
        "a[ x\n]=1; echo src/f",
        r#"PS4='$'"(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
        r#"PS4='$'; PS4+="(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
        r#"PS4='`'"(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
        r#"PS4=( '$' ); PS4+="(echo /usr/lib;/outside/secret/bin>&2)"; set -x; :; echo src/f"#,
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "expected fix8 rejection: {command:?}"
        );
    }
    let payload = "x='b['; x+='$'; x+=\"(echo /usr/lib;/outside/secret/bin>&2)]\"";
    for suffix in [
        "a[ x ]=1",
        "a[0 + x]=1",
        "a[ x ]+=1",
        "a=( [ x ]=1 )",
        "a=([ x ]=1)",
        "a[x>0]=1",
        "a[x|0]=1",
        "a[(x)]=1",
        "a[x&1]=1",
        "a[\nx]=1",
        "for SECONDS in x; do :; done",
        "for RANDOM in x; do :; done",
        "for HISTCMD in x; do :; done",
        "getopts x RANDOM -x",
        "select RANDOM in x; do break; done",
        ": & wait -n -p \"a[x]\"",
    ] {
        let command = format!("{payload}; {suffix}");
        assert!(
            path_confinement_rejection(&command, root).is_some(),
            "expected B1 r6/r7 rejection: {command:?}"
        );
    }
    let read_input = "x='b['; x+='$'; x+=\"(cat\"; x+='$'; x+=\"IFS/../../../../../outside/secret>&2)]\"; a[ x ]=1";
    assert!(
        path_confinement_rejection(read_input, root).is_some(),
        "expected B1 read input rejection"
    );
}

#[test]
fn fix8_matching_assignments_and_urls_stay_allowed() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "URL=https://example.com/a/b echo src/f",
        "PATH=/usr/bin; echo src/f",
        "FOO=a:b; echo src/f",
        "echo 'x=a;b' src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "expected fix8 allow: {command:?}"
        );
    }
}

#[test]
fn fix5_shell_interrupt_shape_is_allowed() {
    let fixture = fixture();
    let root = &fixture.root;
    let shell_interrupt =
        expand_workspace("trap '' TERM; echo ready > <WS>/ready-marker; : x; y", root);
    assert!(
        path_confinement_rejection(&shell_interrupt, root).is_none(),
        "the shell interrupt shape must not be refused for E"
    );
}

#[test]
fn common_forms_stay_allowed_without_command_position_exception() {
    let fixture = fixture();
    let root = &fixture.root;
    for accepted in [
        "find . -name x",
        "grep -rn foo .",
        "ls -la",
        "cargo test",
        "cd frontend && npm test",
        "cat a.txt",
        "ls src/*.rs",
    ] {
        assert!(
            path_confinement_rejection(accepted, root).is_none(),
            "expected common form allow: {accepted:?}"
        );
    }
}

#[test]
fn dot_and_source_are_shell_commands_only_in_command_position() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    for accepted in [
        format!("cd {ws} && python -m sphinx -b html . _build"),
        "cd sub && python -m sphinx -b html . _build".to_string(),
        "cat src/f . _build".to_string(),
        "cat src/f source _build".to_string(),
        format!("grep source {ws}/src/f"),
    ] {
        assert!(
            path_confinement_rejection(&accepted, root).is_none(),
            "expected allow for command-position dot argument: {accepted:?}"
        );
    }
    for rejected in [
        ". ./x".to_string(),
        "source ./x".to_string(),
        r"\. ./x".to_string(),
        "FOO=1 . ./x".to_string(),
        "command . ./x".to_string(),
        "cat src/f && . file".to_string(),
        "true; . ./x".to_string(),
        "if . ./x; then :; fi".to_string(),
        "2>f . ./x".to_string(),
        ">|f . ./x".to_string(),
    ] {
        assert!(
            path_confinement_rejection(&rejected, root).is_some(),
            "expected reject for shell dot command: {rejected:?}"
        );
    }
}

#[test]
fn rewritten_cases_have_accepted_rewrites() {
    let fixture = fixture();
    let root = &fixture.root;
    for accepted in [
        "cargo test",
        "mkdir -p 'output' && printf ok > 'output/result.txt' && ln -s result.txt 'output/current.txt' && test -e /bin/sh",
        "touch src/a.txt src/b.txt",
        "cat src/main.rs src/lib.rs",
        "cat src/f",
        "cd src && cat f",
    ] {
        assert!(
            path_confinement_rejection(accepted, root).is_none(),
            "expected accepted rewrite: {accepted:?}"
        );
    }
}

#[test]
fn fix9_b1_url_exemption_requires_the_whole_assignment_value_to_be_one_url() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "PATH=/usr/bin://outside/secret evil",
        "export PATH=/usr/bin://outside/secret; evil",
        "env PATH=/usr/bin://outside/secret evil",
        "PYTHONPATH=/usr/lib://outside/secret/py python3 -c 'import evilmod'",
        "PATH=/usr/bin:/outside/secret:http://x evil",
        "PATH=/usr/bin:/outside/secret::// evil",
        "PATH=/usr/bin:/outside/secret evil",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B1 rejection: {command:?}"
        );
    }
    for command in [
        "URL=https://example.com/a; echo src/f",
        "URL=https://example.com:8443/a/b; echo src/f",
        "export URL=\"https://example.com/x\"; echo src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "B1 URL allow: {command:?}"
        );
    }
}

#[test]
fn fix9_b2_quoted_assignment_words_after_export_or_env_are_checked() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "export \"PATH=/usr/bin:/outside/secret\"; evil",
        "env \"PATH=/usr/bin:/outside/secret\" evil",
        "export 'PATH'=/usr/bin:/outside/secret; evil",
        "env PATH\"=/usr/bin:/outside/secret\" evil",
        "export 'PATH=/usr/bin:/outside/secret'; evil",
        "env 'PATH=/usr/bin:/outside/secret' evil",
        "export \"PYTHONPATH=/usr/lib:/outside/secret/py\"; python3 -c 'import evilmod'",
        "env \"GIT_EDITOR=echo /usr/lib;/outside/secret/bin\" git config --global -e",
        "export \"FOO=a;b\"; echo src/f",
        "env 'FOO=a;b' echo src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B2 rejection: {command:?}"
        );
    }
    for command in ["echo 'x=a;b' src/f", "git commit -m 'x=a;b'"] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "B2 allow outside export/env context: {command:?}"
        );
    }
}

#[test]
fn fix9_b3_for_select_lists_in_newlines_and_command_positions_are_checked() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "for PATH in /usr/bin:/outside/secret; do evil; done",
        "for PATH\nin /usr/bin:/outside/secret\ndo evil; done",
        "for PS4 in do '$'\"(echo /usr/lib;/outside/secret/bin>&2)\"; do set -x; :; done",
        "set -- /usr/bin:/outside/secret; for PATH; do evil; done",
        "f() { for PATH; do evil; done; }; f /usr/bin:/outside/secret",
        "echo 1 | select PATH in /usr/bin:/outside/secret; do evil; break; done",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B3 rejection: {command:?}"
        );
    }
    for command in ["echo wait for it", "echo wait for it src/f"] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "B3 allow non-command-position keyword: {command:?}"
        );
    }
}

#[test]
fn fix9_point5_nested_bracket_depth_rejects_unclosed_subscript_words() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "export \"x=b[\"; export \"x+=\"'$'\"(echo /usr/lib;/outside/secret/bin>&2)]\"; a[b[0] + x]=1",
        "x='b['; x+='$'; x+=\"(echo /usr/lib;/outside/secret/bin>&2)]\"; a[b[0] + x]=1",
        "a[b[0] + x]=1; echo src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "point 5 nested bracket rejection: {command:?}"
        );
    }
}

#[test]
fn fix9b_b4_variable_side_rules_require_a_non_exempt_slash() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "rc=$?; echo $rc",
        "X=$HOME; echo $X",
        "files=(a b c); echo ok",
        "while getopts ab opt; do :; done",
        "RUSTFLAGS='-C a;b' cargo test",
        "awk -v OFS='\\t' '{print $1}' f.txt",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "B4 slashless allow: {command:?}"
        );
    }
    for command in [
        "PATH='/usr/bin:/outside/secret' evil",
        "PS4='$(echo /usr/lib;/outside/secret/bin>&2)'; set -x; :",
        "x='a;b'; echo 'src/f'",
        "a[b[0] + x]=1; echo 'src/f'",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B4 single-quoted slash rejection: {command:?}"
        );
    }
}

#[test]
fn fix10_b1_portless_url_host_must_contain_a_dot_or_be_localhost() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "PATH=http:///outside/secret evil",
        "export PATH=http:///outside/secret; evil",
        "PYTHONPATH=http:///outside/secret/py python3 -c 'import evilmod'",
        "for PATH in http:///outside/secret; do evil; done",
        "PATH=http://evil/outside/secret evil",
        "export PATH=http://evil/outside/secret; evil",
        "PYTHONPATH=http://evil/outside/secret/py python3 -c 'import evilmod'",
        "for PATH in http://evil/outside/secret; do evil; done",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B1 portless URL rejection: {command:?}"
        );
    }
    for command in [
        "BASE_URL=http://localhost:3000/api npm test",
        "REG=https://registry.npmjs.org/ npm i",
        "URL=http://localhost/x; echo src/f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "B1 URL allow: {command:?}"
        );
    }
}

#[test]
fn fix10_b2_assignment_builtins_check_quoted_assignment_words() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "readonly 'PATH=/usr/bin:/outside/secret'; evil",
        "f() { local 'PATH=/usr/bin:/outside/secret'; evil; }; f",
        "declare 'PATH=/usr/bin:/outside/secret'; evil",
        "typeset 'PATH=/usr/bin:/outside/secret'; evil",
        "readonly 'PS4=$(echo /usr/lib;/outside/secret/bin>&2)'; set -x; :",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B2 quoted assignment builtin rejection: {command:?}"
        );
    }
}

#[test]
fn fix10_b3_redirect_ampersand_keeps_assignment_builtin_context() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "export 2>&1 \"PATH=/usr/bin:/outside/secret\"; evil",
        "export >&2 'PATH=/usr/bin:/outside/secret'; evil",
        "env 2>&1 \"PATH=/usr/bin:/outside/secret\" evil",
        "export &>src/q 'PATH=/usr/bin:/outside/secret'; evil",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B3 redirect ampersand context rejection: {command:?}"
        );
    }
}

#[test]
fn fix10_b4_missing_in_for_select_is_judged_by_following_do() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "function f { for PATH; do evil; done; }; f /usr/bin:/outside/secret",
        "set -- /usr/bin:/outside/secret; time -p for PATH; do evil; done",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B4 missing-in followed by do rejection: {command:?}"
        );
    }
    assert!(
        path_confinement_rejection("echo wait for it src/f", root).is_none(),
        "B4 non-loop for-shaped word stays allowed"
    );
}

#[test]
fn fix10_b5_slash_ending_assignment_followed_by_append_rejects() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "PATH=/; PATH+=outside/secret; evil",
        "PATH=/usr/bin; PATH+=:; PATH+=/; PATH+=outside/secret; evil",
        "export PATH=/ PATH+=outside/secret; evil",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B5 slash-ending assignment then += rejection: {command:?}"
        );
    }
}

#[test]
fn fix10_b6_getopts_is_compared_after_quote_removal() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "'getopts' a: x -a 'a[$(echo /usr/lib;/outside/secret/evil>&2)]'; ((OPTARG)); :",
        "\\getopts a: x -a 'a[$(echo /usr/lib;/outside/secret/evil>&2)]'; ((OPTARG)); :",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "B6 quoted getopts rejection: {command:?}"
        );
    }
}

#[test]
fn fix11_a1_redirect_pipe_keeps_assignment_builtin_context() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "export >|/dev/null \"PATH=/usr/bin:/outside/secret\"; evil",
        "env >|/dev/null \"PATH=/usr/bin:/outside/secret\" evil",
        "export >|src/q \"PATH=/usr/bin:/outside/secret\"; evil",
        "readonly >| /dev/null 'PATH=/usr/bin:/outside/secret'; evil",
        "declare >| /dev/null 'PATH=/usr/bin:/outside/secret'; evil",
        "f() { local >| /dev/null 'PATH=/usr/bin:/outside/secret'; evil; }; f",
        r#"export >|src/q 'PS4=$'"(:;/outside/secret/evil>&2)"; set -x; :"#,
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "A1 redirect pipe context rejection: {command:?}"
        );
    }
}

#[test]
fn fix11_a2_slash_ending_word_and_append_assignment_are_order_independent() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "for PATH in /; do PATH+=outside/secret; evil; done",
        "for PATH in /; do :; done; PATH+=outside/secret; evil",
        "export PYTHONPATH; for PYTHONPATH in /; do PYTHONPATH+=outside/secret/py; done; python3 -c 'import evilmod'",
        "f() { PATH+=outside/secret; evil; }; PATH=/; f",
        "for i in 1 2; do PATH+=outside/secret; evil; PATH=/; done",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "A2 order-independent slash/append rejection: {command:?}"
        );
    }
    assert!(
        path_confinement_rejection("n+=1; cat src/f", root).is_some(),
        "A2 append assignment with a non-exempt slash rejects"
    );
}

#[test]
fn fix11_a3_missing_in_for_select_body_do_or_brace() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "set -- /usr/bin:/outside/secret; for PATH; { evil; }",
        "f() { for PATH; { evil; }; }; f /usr/bin:/outside/secret",
        "function f { for PATH; { evil; }; }; f /usr/bin:/outside/secret",
        "set -- /usr/bin:/outside/secret; for PATH\n{ evil; }",
        "set -- '$(:;/outside/secret/evil>&2)'; for PS4; { set -x; :; }",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "A3 missing-in brace body rejection: {command:?}"
        );
    }
    assert!(
        path_confinement_rejection("echo wait for it src/f", root).is_none(),
        "A3 non-loop for-shaped word stays allowed"
    );
}

#[test]
fn fix11_a4_port_url_still_requires_allowed_host() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "PATH=http://outside:1 evil",
        "export PATH=http://outside:1; evil",
        "PYTHONPATH=http://outside:1 python3 -c 'import evilmod'",
        "for PATH in http://outside:1; do evil; done",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "A4 ported URL host rejection: {command:?}"
        );
    }
    for command in [
        "BASE_URL=http://localhost:3000/api npm test",
        "DB=http://127.0.0.1:5432/x npm test",
        "API=http://host.docker.internal:8080/api npm test",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "A4 ported URL host allow: {command:?}"
        );
    }
}

#[test]
fn fix12_system_prefix_candidate_suffixes_are_checked_independently() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "read PATH <<< '/usr/bin:/outside/secret'; evil",
        "IFS= read -r PATH <<< \"/usr/bin:/outside/secret\"; evil",
        "printf -v PATH '%s' '/usr/bin:/outside/secret'; evil",
        "mapfile -t a <<< '/usr/bin:/outside/secret'; PATH=${a[0]}; evil",
        "make \"PATH=/usr/bin:/outside/secret\" all",
        "export < <(:) 'PATH=/usr/bin:/outside/secret'; evil",
        "env -P /usr/bin:/outside/secret evil",
        "java -cp /usr/lib:/outside/secret Evil",
        "alias e=readonly; e 'PATH=/usr/bin:/outside/secret'; evil",
        "sh -c 'echo /usr/lib;/outside/secret/evil'",
        "bash <<< 'echo /tmp/a;/outside/bin'",
        ". <(echo 'echo /tmp/a;/outside/bin')",
        "mksh -c 'echo /tmp/a;/outside/bin'",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "system-prefix suffix outside path rejection: {command:?}"
        );
    }
    for command in [
        "grep '/usr/lib:/outside' src/f",
        "echo '/usr/lib:/outside'",
        "docker run -v /tmp/x:/tmp/x img",
        "find /usr/lib -path '/usr/lib/*/x'",
        "ls /tmp/日本語/x",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "system-prefix suffix ordinary allow: {command:?}"
        );
    }
}

#[test]
fn fix13_r1_append_assignment_is_counted_after_quote_removal() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "PATH=/usr/.; PATH+=./outside/secret; evil",
        "export PATH=/usr/. PATH+=./outside/secret; evil",
        "export PYTHONPATH=/usr/.; PYTHONPATH+=./outside/secret/py; python3 -c 'import evilmod'",
        "for PATH in /usr/.; do PATH+=./outside/secret; evil; done",
        "PATH=/usr/bin/.; PATH+=./.; PATH+=./outside/secret; evil",
        "PATH=; PATH+=/usr/.; PATH+=./outside/secret; evil",
        "export PATH=/usr/.; export PA\"TH+=\"./outside/secret; evil",
        "export PATH=/usr/.; export PATH\\+=./outside/secret; evil",
        "PATH=/usr/. ; f() { PATH+=./outside/secret ; evil ; } ; f",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "R1 append assignment rejection: {command:?}"
        );
    }
    assert!(
        path_confinement_rejection("n+=1; echo ok", root).is_none(),
        "R1 append assignment without non-exempt slash stays allowed"
    );
}

#[test]
fn fix13_localhost_is_compared_case_insensitively() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "BASE_URL=http://LOCALHOST:3000/api npm test",
        "BASE_URL=http://LocalHost/api npm test",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "localhost case-insensitive URL allow: {command:?}"
        );
    }
}

#[test]
fn fix14_g1_brace_only_glob_words_use_static_path_and_split() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "env -P /usr/bin}:/outside/secret evil",
        "java -cp /usr/lib}:/outside/secret Evil",
        "make \"PATH=\"/usr/bin}:/outside/secret all",
        "exec /usr/lib}/outside/secret",
        "env -P }:/outside/secret evil",
        "read PATH <<< '/usr/bin:/outside/secret:'}; evil",
        "sh -c 'cat /outside/secret/f #'}",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "G1 brace-only glob word rejection: {command:?}"
        );
    }
}

#[test]
fn fix14_g2_real_glob_words_add_embedded_candidates() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "sh -c 'cat /outside/secret/f #'*",
        "sh -c 'cat /outside/secret/f #'?",
        "sh -c 'cat /outside/secret/f #'[",
        "env -P x*:/outside/secret evil",
        "env -P x?:/outside/secret evil",
        "make \"PATH=\"/usr/bin*:/outside/secret all",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "G2 glob embedded candidate rejection: {command:?}"
        );
    }
}

#[test]
fn fix14_sp_separators_include_whitespace_and_shell_quotes() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "sh -c '/bin/cat /outside/secret/f'",
        "sh -c '/usr/bin/env /outside/secret/evil'",
        "read A PATH <<< '/usr/bin /outside/secret'; evil",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_some(),
            "SP whitespace-separated suffix rejection: {command:?}"
        );
    }
}

#[test]
fn fix14_allowed_glob_url_and_system_path_forms_stay_allowed() {
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "cat app/[id]/page.tsx",
        "curl http://localhost:3000/api?x=1",
        "ls src/a[1]/b",
        "docker ps --format {{.ID}}/{{.Names}}",
        "sh -c '/bin/ls src'",
    ] {
        assert!(
            path_confinement_rejection(command, root).is_none(),
            "fix14 ordinary allow: {command:?}"
        );
    }
}
