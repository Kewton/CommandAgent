#![cfg(unix)]

use std::path::{Path, PathBuf};

use commandagent::tools::bash::path_confinement_rejection;
use serde::Deserialize;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    for directory in ["sub", "bin", "src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("lf")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

// Placeholder so the source does not spell the busy-loop body shape.
fn command(text: &str) -> String {
    text.replace("<EMPTY>", ":")
}

const PROBE_REJECTS: &[&str] = &[
    r#"env -u sh -uc PATH=.:.. evil"#,
    r#"env -u sh -uc PYTHONPATH=.:.. python3 -c 'import evilmod'"#,
    r#"set -k; env evil sh -c PATH=.:.."#,
    r#"shopt -so keyword; env evil sh -c PATH=.:.."#,
    r#"set -k; python3 -c 'import evilmod' sh -c PYTHONPATH=.:.."#,
    r#"shopt -so keyword; python3 -c 'import evilmod' sh -c PYTHONPATH=.:.."#,
    r#"declare a=() echo PATH=.:..; evil"#,
    r#"declare a=() echo PYTHONPATH=.:..; export PYTHONPATH; python3 -c 'import evilmod'"#,
    r#"declare -x a=() echo PYTHONPATH=.:..; python3 -c 'import evilmod'"#,
    r#"typeset a=() echo PATH=.:..; evil"#,
    r#"readonly a=() echo PATH=.:..; evil"#,
    r#"f() { local a=() echo PATH=.:..; evil; }; f"#,
    r#"declare a=() echo 'PATH[0]=.:..'; evil"#,
    r#"declare -l a=() echo PATH=LF; evil"#,
    r#"declare -n a=() echo r=PATH; r=.:..; evil"#,
    r#"export < <(true) echo PATH=.:..; evil"#,
    r#"env -u < <(true) echo PATH=.:.. evil"#,
    r#"env {P..P..0}ATH=.:.. evil"#,
    r#"env {P..P..99999999999999999999}ATH=.:.. evil"#,
    r#"env -P >f .:.. evil"#,
    r#"env {P..P}ATH=.:.. evil"#,
    r#"export {P..P}ATH=.:..; evil"#,
    r#"declare {P..P}ATH=.:..; evil"#,
    r#"env {P..P}YTHONPATH=.:.. python3 -c 'import evilmod'"#,
    r#"export {P..P}YTHONPATH=.:..; python3 -c 'import evilmod'"#,
    r#"export {P..P}WD=..; PYTHONPATH=$PWD python3 -c 'import evilmod'"#,
    r#"{e..e}nv -P .:.. evil"#,
    r#"env -{P..P} .:.. evil"#,
    r#"printf -v {P..P}ATH .:..; evil"#,
    r#"declare 'PATH[0]=.:..'; evil"#,
    r#"declare PATH\[0\]=.:..; evil"#,
    r#"declare 'PYTHONPATH[0]=.:..'; export PYTHONPATH; python3 -c 'import evilmod'"#,
    r#"typeset 'PATH[0]=.:..'; evil"#,
    r#"readonly 'PATH[0]=.:..'; evil"#,
    r#"f() { local 'PATH[0]=.:..'; evil; }; f"#,
    r#"eval 'PATH=.:\..' evil"#,
    r#"eval 'PATH=.:""..' evil"#,
    r#"eval 'PYTHONPATH=.:\..' python3 -c 'import evilmod'"#,
    r#"declare -l PATH=lfx; evil"#,
    r#"shopt -so keyword; rg --pre evil x f PATH=.:.."#,
    r#"shopt -so keyword; grep x f LD_LIBRARY_PATH=.:.."#,
    r#"shopt -so keyword; grep x f LD_PRELOAD=.:lf"#,
    r#"shopt -so keyword; rg x f DYLD_LIBRARY_PATH=.:.."#,
    r#"shopt -o -s keyword; grep x f LD_LIBRARY_PATH=.:.."#,
    r#"PATH=$PWD:'$PATH' evil"#,
    r#"HOME=';lf'; LUA_PATH=x:~ lua app.lua"#,
    r#"declare {a[0],{P,P}ATH=.:..,b[0]}>f; evil"#,
    r#"declare {a[0],{P,P}YTHONPATH=.:..,b[0]}>f; export PYTHONPATH; python3 -c 'import evilmod'"#,
    r#"exec -a {a[0],env,-P.:..,evil,b[0]}>f"#,
    r#"printf < <(true) -v PATH .:..; evil"#,
    r#"printf < <(true) -v PYTHONPATH .:..; export PYTHONPATH; python3 -c 'import evilmod'"#,
    r#"read < <(echo .:..) -r PATH; evil"#,
    r#"declare < <(true) -n r; r=PATH; r=.:..; evil"#,
    r#"env < <(true) -P .:.. evil"#,
    r#"env < <(true) -S 'P""ATH=.:.. evil'"#,
    r#"eval < <(true) 'env -P .:.. evil'"#,
    r#"trap < <(true) 'env -P .:.. evil' EXIT"#,
    r#"compgen < <(true) -C 'env -P .:.. evil' x"#,
    r#"a[b[0]]=1 printf -v PATH .:..; evil"#,
    r#"a[b[0]]=1 printf -v PYTHONPATH .:..; export PYTHONPATH; python3 -c 'import evilmod'"#,
    r#"a[b[0]]=1 declare -n r; r=PATH; r=.:..; evil"#,
    r#"a[b[0]]=1 env -P .:.. evil"#,
    r#"a[b[0]]=1 eval 'env -P .:.. evil'"#,
    r#"a[b[0]]=1 trap 'env -P .:.. evil' EXIT"#,
    r#"a[b[0]]=1 compgen -C 'env -P .:.. evil' x"#,
    r#"a=( 0 [PATH\ =\ 1-1]=x ); evil"#,
    r#"a=( 0 ['PATH = 1 - 1']=x ); evil"#,
    r#"set -k; sh -c evil PATH=.:.."#,
    r#"set -o keyword; sh -c evil PATH=.:.."#,
    r#"set -k; bash -c 'python3 -c "import evilmod"' PYTHONPATH=.:.."#,
    r#"set -k; grep x f LD_LIBRARY_PATH=.:.."#,
    r#"set -k; rg x f DYLD_LIBRARY_PATH=.:.."#,
    "shopt -s expand_aliases\nalias p='printf -v'\np PATH .:..\nevil",
    "shopt -s expand_aliases\nalias p='printf -v'\np PYTHONPATH .:..\nexport PYTHONPATH\npython3 -c 'import evilmod'",
    "shopt -s expand_aliases\nalias d='declare -n'\nd r\nr=PATH\nr=.:..\nevil",
    "shopt -s expand_aliases\nalias e=env\ne -P .:.. evil",
    "shopt -s expand_aliases\nalias ev=eval\nev 'env -P .:.. evil'",
    r#"echo evil | xargs env -P .:.."#,
    r#"xargs env -P .:.. <<< evil"#,
    r#"find . -maxdepth 0 -exec env -P .:.. evil \;"#,
    r#"echo '' | xargs env -S 'P""ATH=.:.. evil'"#,
    r#"find . -maxdepth 0 -exec env -S 'P""ATH=.:.. evil' \;"#,
    "env {PATH=.:..,X=1}>f evil",
    "env {PYTHONPATH=.:..,X=1}>f python3 -c 'import evilmod'",
    "export {PATH=.:..,X=1}>f; evil",
    "env {-i,-P.:..}>f evil",
    "{env,env}>f -P .:.. evil",
    ": {PATH[0]}>f; evil",
    "echo hi {PATH[0]}>f; evil",
    ": {a[PATH=1-1]}>f; evil",
    "echo hi {a[PATH=1-1]}>f; evil",
    "coproc myjob for PATH in .:..; do evil; done",
    "coproc myjob for PYTHONPATH in .:..; do python3 -c 'import evilmod'; done",
    "coproc myjob if printf -v PATH .:..; then evil; fi",
    "coproc myjob if printf -v PYTHONPATH .:..; then export PYTHONPATH; python3 -c 'import evilmod'; fi",
    "coproc myjob if declare -n r; then r=PATH; r=.:..; evil; fi",
    "coproc myjob if env -P .:.. evil; then :; fi",
    "coproc myjob while env -P .:.. evil; do break; done",
    "coproc myjob until env -P .:.. evil; do <EMPTY>; done",
    "coproc myjob if eval 'env -P .:.. evil'; then :; fi",
    "coproc myjob if compgen -C 'env -P .:.. evil' x; then :; fi",
    "a[0]=1 printf -v PATH .:..; evil",
    "a[0]=1 printf -v PYTHONPATH .:..; export PYTHONPATH; python3 -c 'import evilmod'",
    "a[0]=1 declare -n r; r=PATH; r=.:..; evil",
    "a[0]=1 env -P .:.. evil",
    "a[0]=1 eval 'env -P .:.. evil'",
    "a[0]=1 trap 'env -P .:.. evil' EXIT",
    "a[0]=1 compgen -C 'env -P .:.. evil' x",
    "a[0]+=1 env -P .:.. evil",
    "a[PATH=1-1]=1 evil",
    "PATH=../outside evil",
    "PATH=~ evil",
    "PYTHONPATH=../outside/py python3 -c 'import evilmod'",
    "HOME=/; PATH=~/outside/secret; evil",
    "env -P /usr/bin:../outside evil",
    "PATH=.; PATH+=.; evil",
    "PATH=l; PATH+=f; evil",
    "export PYTHONPATH=.; PYTHONPATH+=.; python3 -c 'import evilmod'",
    "for PATH in .:..; do evil; done",
    "for PATH in .:lf; do evil; done",
    "export PYTHONPATH; for PYTHONPATH in .:..; do python3 -c 'import evilmod'; done",
    "set -- .:..; for PATH; do evil; done",
    "PATH[0]=..; evil",
    "PATH[0]=lf; evil",
    "HOME=..; PATH[0]=~; evil",
    "PATH=(.:..); evil",
    "PATH=(.:lf); evil",
    "LD_LIBRARY_PATH='x;..' cmd",
    "LD_LIBRARY_PATH='x;lf' cmd",
    "LUA_PATH='x;lf' lua app.lua",
    "LUA_CPATH='x;lf' lua app.lua",
    "LD_AUDIT=../outside/x.so true",
    "DYLD_FALLBACK_LIBRARY_PATH=../outside cmd",
    "PYTHONUSERBASE=../outside python3 -c 'import evilmod'",
    "GIT_EXEC_PATH=../outside git evil",
    "/usr/bin/env -P /usr/bin:../outside evil",
    "env - -P /usr/bin:../outside evil",
    "env -iP/usr/bin:../outside evil",
    "env --path=/usr/bin:../outside evil",
    "env --path /usr/bin:../outside evil",
    "nice env -P /usr/bin:../outside evil",
    "FOO=1 env -P /usr/bin:../outside evil",
    "PATH=bin:$PATH:.. evil",
    "env -P /usr/bin:../out* evil",
    "declare -n r=PATH; r=..; evil",
    "PATH='$PATH' evil",
    "PATH=lf evil",
    "export PATH=../outside; evil",
    "env PATH=~ evil",
    "PATH+=:../outside; evil",
    "X=..; PATH=$X evil",
    "NODE_PATH=../outside node app.js",
    "LD_PRELOAD=../outside/x.so cmd",
    "BASH_ENV=../outside/rc bash -c true",
    "env -P../outside evil",
    "env -iP /usr/bin:~ evil",
    "! PATH=.:.. evil",
    "time PATH=.:.. evil",
    "if PATH=.:.. evil; then :; fi",
    "make PATH=.:.. all",
    "read PATH < f; evil",
    "GEM_HOME=lf gem list",
    "/usr/bin/ENV -P ..:x evil",
    "ENV=lf sh -i",
    "2>&1 PATH=.:.. evil",
    "</dev/null PATH=.:.. evil",
    ">/dev/null PATH=.:lf evil",
    "2>&1 PYTHONPATH=.:.. python3 -c 'import evilmod'",
    "2>&1 env -P /usr/bin:../outside evil",
    "env </dev/null -P /usr/bin:../outside evil",
    "export </dev/null PATH=.:..; evil",
    "HOME=..; 2>&1 PATH=.:~ evil",
    "read < f PATH; evil",
    "for PATH in do .:..; do evil; done",
    "for PATH in do .:lf; do evil; done",
    "PATH[0+0]=.:..; evil",
    "PATH[1-1]=.:lf; evil",
    "declare PATH[0+0]=.:..; evil",
    "declare -a PATH='(..)'; evil",
    "declare -a 'PATH=(.:..)'; evil",
    "declare -a PATH=\\(..\\); evil",
    "typeset -a PATH='(lf)'; evil",
    "function f { PATH=.:.. evil; }; f",
    "function f { env -P .:.. evil; }; f",
    "printf -vPATH .:..; evil",
    "printf -v 'PATH[0]' .:..; evil",
    "read -aPATH < f; evil",
    "read 'PATH[0]' < f; evil",
    "env -- PATH=.:.. evil",
    "env -- PYTHONPATH=.:.. python3 -c 'import evilmod'",
    "env -P{.,..} evil",
    "env PATH={.,..} evil",
    "env --path={.,..} evil",
    "export PATH={.,..}; evil",
    "nice -n 10 env -P /usr/bin:../outside evil",
    "nice -n 10 env PATH=.:.. evil",
    "exec -a foo env -P /usr/bin:../outside evil",
    "stdbuf -o L env PATH=.:.. evil",
    "timeout -s TERM 10 env PATH=.:.. evil",
    "caffeinate env -P /usr/bin:../outside evil",
    "arch -arm64 env -P /usr/bin:../outside evil",
    "setsid env PATH=.:.. evil",
    "ionice env PATH=.:.. evil",
    "gtimeout 10 env -P /usr/bin:../outside evil",
    "coproc PATH=.:.. evil",
    "/usr/bin/ENV -S 'PATH=.:.. evil'",
    "/usr/bin/ENV -S '-P .. evil'",
    "env -a foo PATH=.:.. evil",
    "env --u FOO PATH=.:.. evil",
    "PATH=$PATH:'$PATH' evil",
    "declare -n r; r=PATH; r=..; evil",
    "declare -n r=PATH[0]; r=..; evil",
    "LUA_PATH_5_4='x;lf' lua app.lua",
    "LUA_CPATH_5_4='x;..' lua app.lua",
    "PATH=${PATH:=..} evil",
    ": ${PATH:=..}; evil",
    ">| echo PATH=.:.. evil",
    ">| echo PYTHONPATH=.:.. python3 -c 'import evilmod'",
    ">| echo env -P /usr/bin:../outside evil",
    "env >| f -P /usr/bin:../outside evil",
    "read >| f PATH; evil",
    "printf >| f -v PATH .:..; evil",
    "env 2>&1 -P /usr/bin:../outside evil",
    "env 2>&1 -P .:.. evil",
    "env 2>/dev/null -P /usr/bin:../outside evil",
    "env 0</dev/null -P .:.. evil",
    "/usr/bin/ENV 2>&1 -S '-P .:.. evil'",
    "declare 2>&1 -i PATH; PATH=1-1; evil",
    "declare 2>&1 -l PATH; PATH=LF; evil",
    "declare 2>&1 -n r; r=PATH; r=.:..; evil",
    "declare </dev/null -n r; r=PATH; r=.:..; evil",
    "env {P,P}ATH=.:.. evil",
    "env {P,P}ATH=.:lf evil",
    "export {P,P}ATH=.:..; evil",
    "declare {P,P}ATH=.:..; evil",
    "env {P,P}YTHONPATH=.:.. python3 -c 'import evilmod'",
    "env {-i,-P} .:.. evil",
    "env {-i,-P.:..} evil",
    "env {-i,-S} '-P .:.. evil'",
    "{e,e}nv -P .:.. evil",
    "{e,e}nv -S '-P .:.. evil'",
    "eval 'PATH=.. evil'",
    "eval 'PATH=.:.. evil'",
    "eval 'PATH=.. '; evil",
    "eval 'PATH=lf '; evil",
    "eval 'PYTHONPATH=.. python3 -c \"import evilmod\"'",
    "eval 'env -P .:.. evil'",
    "trap 'PATH=.. evil' EXIT",
    "trap 'PATH=.:.. evil' 0",
    "trap 'env -P .:.. evil' EXIT",
    "export for BASH_ENV in PATH=.:..; evil",
    "export for BASH_ENV in PYTHONPATH=.:..; python3 -c 'import evilmod'",
    "export for BASH_ENV in PATH=.:lf; evil",
    "HOME=..; export for BASH_ENV in PATH=.:~; evil",
    "declare -a for BASH_ENV in PATH='(..)'; evil",
    "(( PATH = 1 - 1 )); evil",
    "((PATH=1-1)); evil",
    "let PATH=1-1; evil",
    "declare -i PATH=1-1; evil",
    "declare -l PATH=LF; evil",
    "declare -l PYTHONPATH=LF; python3 -c 'import evilmod'",
    "X=\"'\" PATH=$PATH:'$PATH' evil",
    "PATH=$PATH:'$'\"PATH\" evil",
    "wait -p PATH",
    "exec {PATH}>f; evil",
    "sudo -u root env PATH=.:.. evil",
    "nohup env -P .:.. evil",
    "trap -- 'env -P .:.. evil' EXIT",
    "trap -- 'env -P /usr/bin:../outside evil' EXIT",
    "trap -- 'env P\"\"ATH=.:.. evil' EXIT",
    "trap -- 'env P\"\"YTHONPATH=.:.. python3 -c \"import evilmod\"' EXIT",
    "eval -- 'env -P .:.. evil'",
    "eval -- 'env -P /usr/bin:../outside evil'",
    "eval -- 'printf -v P\"\"YTHONPATH .:..; export P\"\"YTHONPATH; python3 -c \"import evilmod\"'",
    "set -a; eval ': ${PYTHONPATH[0]=..}; python3 -c \"import evilmod\"'",
    "set -a; trap ': ${PYTHONPATH[0]=..}; python3 -c \"import evilmod\"' EXIT",
    "eval 'unset P\"\"ATH; : ${PATH[0]=..}; evil'",
    ": ${PATH[0]=..}; evil",
    "echo ${PYTHONPATH[0]:=..}; python3 x.py",
    "coproc env -P /usr/bin:../outside evil",
    "coproc env -P .:.. evil",
    "coproc /usr/bin/ENV -S '-P .:.. evil'",
    "coproc myjob { env -P .:.. evil; }",
    "coproc PATH { evil; }",
    "arch -arch arm64 env -P /usr/bin:../outside evil",
    "arch -arch x86_64 env -P .:.. evil",
    "arch -arch arm64 /usr/bin/ENV -S '-P .:.. evil'",
    "unset 'a[PATH = 1 - 1]'; evil",
    "unset 'a[PATH=1-1]'; evil",
    "test -v 'a[PATH = 1 - 1]'; evil",
    "[ -v 'a[PATH = 1 - 1]' ]; evil",
    "test -R 'a[PATH = 1 - 1]'; evil",
    "(( ((1)), PATH = 1 - 1 )); evil",
    "echo hi {PATH}>f; evil",
    ": {PATH}>f; evil",
    "true {PATH}>f; evil",
    "compgen -C 'PATH=..;evil' x",
    "compgen -C 'env -P .:.. evil' x",
    "complete -C 'env -P .:.. evil' x",
    "bind -x '\"\\C-x\": env -P .:.. evil'",
    "nice --bogus env -P .:.. evil",
    "sudo --frobnicate env PATH=.:.. evil",
    "x --opt=ENV=ok,PATH=.. y",
    "x --opt=PATH+=.. y",
    "{ PATH=.:.. evil; }",
    "if true; then PATH=.:.. evil; fi",
    "(PATH=.:.. evil)",
    "x | PATH=.:.. evil",
];

const PROBE_ALLOWS: &[&str] = &[
    r#"sh -c 'echo hi'"#,
    r#"bash -c 'cargo test'"#,
    r#"bash -ec 'make all'"#,
    r#"sh -c 'PYTHONPATH=src pytest'"#,
    r#"OLD_PWD=1 PYTHONPATH=$PWD pytest"#,
    r#"echo "PWD check" && PYTHONPATH=$PWD pytest"#,
    r#"git grep '${PATH:='"#,
    r#"git grep '${PYTHONPATH:='"#,
    r#"python3 -c 's = "${PATH:=default}"'"#,
    r#"ruby -e 'ENV["RAILS_ENV"]'"#,
    r#"ruby -e 'ENV["HOME"] || "default"'"#,
    "python3 -c 'import os; print(os.environ[\"PATH\"])'",
    "python3 -c 'import os; print(os.environ[\"PYTHONPATH\"])'",
    "node -e 'console.log(process.env[\"PATH\"])'",
    "ruby -e 'puts ENV[\"PATH\"]'",
    "awk 'BEGIN { print ENVIRON[\"PATH\"] }'",
    "jq '.[\"PATH\"]' config.json",
    "pytest -k 'test_foo[ENV]'",
    "echo '${PATH:=default}'",
    "echo '${PATH=bin}'",
    "grep '${PATH:=' script.sh",
    "rg '${PYTHONPATH:=}' src",
    "printf '%s\\n' '${PATH:=default}'",
    "env -iuPYTHONPATH pytest",
    "export -n FOO && PATH=bin:$PATH cmd",
    "echo hi {fd}>f",
    "exec {fd}>out.log",
    "PATH=bin:$PATH cmd",
    "PYTHONPATH=src python3 -m app",
    "PYTHONPATH=. pytest",
    "echo $PATH",
    "PATH= cmd",
    "echo 'PATH=~'",
    "grep 'PATH=$HOME/bin' .bashrc",
    "PYTHONPATH=evil printf '%s' 'print(1)' > s.py; python3 s.py",
    "env FOO=1 PYTHONPATH=. python3 -m unittest tests/x.py",
    "PATH+=:bin cmd",
    "for p in a b; do echo $p; done",
    "printf '%s\n' PATH",
    "printf '%s=%s\n' ENV production",
    "printf '%s\n' PYTHONPATH",
    "read -p PATH line",
    "env -P /usr/bin:/bin ls",
    "PYTHONPATH=src pytest",
    "PATH=\"$PATH:bin\" cmd",
    "export PATH=\"$PATH:./bin\"",
    "NODE_ENV=production npm test",
    "env -i PATH=/usr/bin:/bin cmd",
    "unset PYTHONPATH",
    "cat $PYTHONPATH/x 2>&1",
    "echo PATH=.. ; ls",
    "grep -n PATH Makefile",
    "for f in *.py; do python3 $f; done",
    "printenv PATH",
    "find env -type f",
    "find env -name '*.rs'",
    "pytest tests/env -q",
    "pytest tests/env -k test_foo",
    "git log src/env -n 5",
    "git diff env -w",
    "python3 -m venv env --clear",
    "uv venv env --python 3.12",
    "env --help",
    "env --version",
    "2>&1 echo 'PATH=~'",
    "2>/dev/null grep 'PATH=~' .bashrc",
    "2>&1 printf '%s\n' PATH",
    "printf '%s %s\n' -v PATH",
    "printf -- -v PATH",
    "PATH=\"bin:$PATH\" cmd && echo '$PATH'",
    "env -u PYTHONPATH pytest",
    "env --unset=PYTHONPATH pytest",
    "env -u LD_LIBRARY_PATH cargo test",
    "env -u NODE_PATH node app.js",
    "unset PYTHONPATH",
    "test -n \"$PATH\"",
    "[ -n \"$PYTHONPATH\" ]",
    "nice -n 10 cargo test",
    "timeout --foreground 60 cargo test",
    "sudo -E make install",
    "arch -arm64 cargo build",
    "coproc cat file",
    "ls {1..300}",
    "eval -- 'printf -v P\"\"ATH .:..; evil'",
    "trap -- 'export P\"\"ATH=.:..; evil' EXIT",
    "eval \"$(ssh-agent -s)\"",
    "export PATH",
    "LUA_PATH='./?.lua;;' lua app.lua",
    "cargo test",
    "make all",
    "env cargo test",
];

const ORDINARY_COMMANDS: &[&str] = &[
    r#"PYTHONPATH=. pytest"#,
    r#"PYTHONPATH=src pytest -q"#,
    r#"PYTHONPATH=src python3 -m app"#,
    r#"PYTHONPATH=$PWD pytest"#,
    r#"PYTHONPATH="$PWD" python3 -m unittest"#,
    r#"PYTHONPATH=${PWD} pytest"#,
    r#"PYTHONPATH=src:tests pytest"#,
    r#"PYTHONPATH="src:$PYTHONPATH" pytest"#,
    r#"PYTHONPATH=./src python3 main.py"#,
    r#"PATH=bin:$PATH cmd"#,
    r#"PATH="$PATH:./bin" make"#,
    r#"PATH=./node_modules/.bin:$PATH eslint ."#,
    r#"PATH=/usr/bin:/bin make"#,
    r#"export PATH="$PATH:./bin""#,
    r#"export PYTHONPATH=src"#,
    r#"NODE_PATH=lib node app.js"#,
    r#"NODE_PATH=./lib npm test"#,
    r#"RUBYLIB=lib ruby -Itest test/a_test.rb"#,
    r#"PERL5LIB=lib prove -r t"#,
    r#"CLASSPATH=build/classes java Main"#,
    r#"LD_LIBRARY_PATH=target/release ./bin/app"#,
    r#"GEM_HOME=vendor/bundle bundle install"#,
    r#"LUA_PATH='./?.lua;;' lua app.lua"#,
    r#"PATH+=:bin cmd"#,
    r#"env PYTHONPATH=src pytest"#,
    r#"env -u PYTHONPATH pytest"#,
    r#"env -i PATH=/usr/bin:/bin cmd"#,
    r#"env -P /usr/bin:/bin ls"#,
    r#"env FOO=1 cargo test"#,
    r#"env RUST_LOG=debug cargo test"#,
    r#"make PYTHONPATH=src test"#,
    r#"unset PYTHONPATH"#,
    r#"export PATH"#,
    r#"echo $PATH"#,
    r#"echo "$PYTHONPATH""#,
    r#"printenv PATH"#,
    r#"printenv PYTHONPATH"#,
    r#"env | grep PATH"#,
    r#"env | sort"#,
    r#"which python3"#,
    r#"type -a python3"#,
    r#"command -v cargo"#,
    r#"test -n "$PATH""#,
    r#"[ -n "$PYTHONPATH" ]"#,
    r#"cat $PYTHONPATH/x"#,
    r#"ls ${PYTHONPATH%%:*}"#,
    r#"python3 -c 'import sys; print(sys.path)'"#,
    r#"python3 -c 'import os; print(os.environ["PATH"])'"#,
    r#"python3 -c 'import os; print(os.environ.get("PYTHONPATH"))'"#,
    r#"node -e 'console.log(process.env.PATH)'"#,
    r#"node -e 'console.log(process.env["NODE_PATH"])'"#,
    r#"ruby -e 'puts ENV["PATH"]'"#,
    r#"ruby -e 'ENV["RAILS_ENV"]="test"; puts 1'"#,
    r#"ruby -e 'ENV["HOME"] || "default"'"#,
    r#"awk 'BEGIN { print ENVIRON["PATH"] }'"#,
    r#"jq '.["PATH"]' config.json"#,
    r#"jq -r .env package.json"#,
    r#"grep -n PATH Makefile"#,
    r#"grep -rn 'PYTHONPATH' ."#,
    r#"rg 'LD_LIBRARY_PATH' src"#,
    r#"rg -n '\$PATH' scripts"#,
    r#"git grep '${PATH:='"#,
    r#"git grep -n PYTHONPATH"#,
    r#"echo 'PATH=~'"#,
    r#"echo '${PATH:=default}'"#,
    r#"printf '%s\n' "$PATH""#,
    r#"grep '${PATH:=' script.sh"#,
    r#"python3 -c 's = "${PATH:=default}"'"#,
    r#"git commit -m 'Set ENV=dev by default'"#,
    r#"git log --oneline -- env"#,
    r#"git diff -- .env.example"#,
    r#"sed -i 's/^ENV=.*/ENV=prod/' app.env"#,
    r#"sed -n '1,20p' .envrc"#,
    r#"cat .env.example"#,
    r#"ls env"#,
    r#"find env -type f"#,
    r#"find . -name '*.env'"#,
    r#"pytest tests/env -q"#,
    r#"pytest -k 'test_foo[ENV]'"#,
    r#"python3 -m venv env"#,
    r#"source env/bin/activate"#,
    r#"uv venv env --python 3.12"#,
    r#"env --help"#,
    r#"cargo test"#,
    r#"cargo build --release"#,
    r#"npm test"#,
    r#"npm run build"#,
    r#"make all"#,
    r#"pytest -x"#,
    r#"NODE_ENV=production npm run build"#,
    r#"RUST_BACKTRACE=1 cargo test"#,
    r#"RAILS_ENV=test bundle exec rspec"#,
    r#"timeout 600 cargo test"#,
    r#"nice -n 10 cargo test"#,
    r#"time cargo build"#,
    r#"for f in *.py; do python3 $f; done"#,
    r#"for p in a b; do echo $p; done"#,
    r#"while read -r line; do echo "$line"; done < list.txt"#,
    r#"eval "$(ssh-agent -s)""#,
    r#"export -n FOO && PATH=bin:$PATH cmd"#,
    r#"exec {fd}>out.log"#,
    r#"printf '%s\n' PYTHONPATH"#,
    r#"echo PATH=.. ; ls"#,
    "python3 - <<'EOF'\nfor k in (\"PATH\", \"ENV\"):\n    print(k)\nEOF",
];

const SEARCH_PATH_PREFIX: &str = "bash_path_confinement_error: search-path entry ";

// Rejections that an earlier guard produces before the search-path check.
const PROBE_EARLIER_GUARD: &[&str] = &[
    "echo hi {PATH[0]}>f; evil",
    "echo hi {a[PATH=1-1]}>f; evil",
    "nice --bogus env -P .:.. evil",
    "sudo --frobnicate env PATH=.:.. evil",
];

// Admitted limits, paired with the limits described in SECURITY.md. These
// stay accepted.
const KNOWN_LIMIT_INTEGER_VALUES: &[&str] = &[
    "a[PATH=1-1]=1 evil",
    "(( PATH = 1 - 1 )); evil",
    "((PATH=1-1)); evil",
    "let PATH=1-1; evil",
    "unset 'a[PATH = 1 - 1]'; evil",
    "unset 'a[PATH=1-1]'; evil",
    "test -v 'a[PATH = 1 - 1]'; evil",
    "[ -v 'a[PATH = 1 - 1]' ]; evil",
    "test -R 'a[PATH = 1 - 1]'; evil",
    "(( ((1)), PATH = 1 - 1 )); evil",
    "echo hi {PATH}>f; evil",
];

const KNOWN_LIMIT_OTHER_PROGRAM_ARGUMENTS: &[&str] =
    &["x --opt=ENV=ok,PATH=.. y", "x --opt=PATH+=.. y"];

const KNOWN_LIMIT_EVAL_QUOTED_NAME: &[&str] = &[
    "eval -- 'printf -v P\"\"YTHONPATH .:..; export P\"\"YTHONPATH; python3 -c \"import evilmod\"'",
];

// Allow-list inputs that another guard refuses before #1425, plus the one
// accepted new refusal (`read -p PATH line`).
const PROBE_PINNED_REJECTIONS: &[&str] = &[
    "env FOO=1 PYTHONPATH=. python3 -m unittest tests/x.py",
    "for p in a b; do echo $p; done",
    "read -p PATH line",
    "export PATH=\"$PATH:./bin\"",
    "env -i PATH=/usr/bin:/bin cmd",
    "cat $PYTHONPATH/x 2>&1",
    "for f in *.py; do python3 $f; done",
    "2>&1 echo 'PATH=~'",
    "2>/dev/null grep 'PATH=~' .bashrc",
    "test -n \"$PATH\"",
    "[ -n \"$PYTHONPATH\" ]",
    "ls {1..300}",
    "eval \"$(ssh-agent -s)\"",
    "LUA_PATH='./?.lua;;' lua app.lua",
    // #1630 refuses it: the trap action holds a `..` search-path entry.
    "trap -- 'export P\"\"ATH=.:..; evil' EXIT",
];

// Ordinary commands another guard already refuses. The search-path check adds
// no refusal here.
const ORDINARY_ALREADY_REJECTED: &[&str] = &[
    r#"PATH="$PATH:./bin" make"#,
    r#"PATH=./node_modules/.bin:$PATH eslint ."#,
    r#"PATH=/usr/bin:/bin make"#,
    r#"export PATH="$PATH:./bin""#,
    r#"LUA_PATH='./?.lua;;' lua app.lua"#,
    r#"env -i PATH=/usr/bin:/bin cmd"#,
    r#"test -n "$PATH""#,
    r#"[ -n "$PYTHONPATH" ]"#,
    r#"cat $PYTHONPATH/x"#,
    r#"ls ${PYTHONPATH%%:*}"#,
    r#"printf '%s\n' "$PATH""#,
    r#"source env/bin/activate"#,
    r#"for f in *.py; do python3 $f; done"#,
    r#"for p in a b; do echo $p; done"#,
    r#"while read -r line; do echo "$line"; done < list.txt"#,
    r#"eval "$(ssh-agent -s)""#,
];

fn ordinary_fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    for directory in ["sub", "bin", "src", "lib", "tests", "env", "scripts"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

fn assert_search_path_rejection(input: &str, root: &Path) {
    let rejection = path_confinement_rejection(input, root)
        .unwrap_or_else(|| panic!("expected a search-path rejection: {input:?}"));
    assert!(
        rejection.message.starts_with(SEARCH_PATH_PREFIX),
        "expected the search-path wording: {input:?}; got {}",
        rejection.message
    );
    assert!(
        rejection
            .message
            .contains("put the tool or module inside the workspace"),
        "{input:?}: {}",
        rejection.message
    );
    assert!(
        rejection.reason.starts_with("search-path entry "),
        "{input:?}: {}",
        rejection.reason
    );
}

#[test]
fn probe_rejects_are_refused_with_the_search_path_wording() {
    let fixture = fixture();
    let root = &fixture.root;
    let mut known_limits: Vec<&str> = Vec::new();
    known_limits.extend_from_slice(KNOWN_LIMIT_INTEGER_VALUES);
    known_limits.extend_from_slice(KNOWN_LIMIT_OTHER_PROGRAM_ARGUMENTS);
    known_limits.extend_from_slice(KNOWN_LIMIT_EVAL_QUOTED_NAME);
    assert_eq!(PROBE_REJECTS.len(), 308);
    assert_eq!(KNOWN_LIMIT_INTEGER_VALUES.len(), 11);
    assert_eq!(KNOWN_LIMIT_OTHER_PROGRAM_ARGUMENTS.len(), 2);
    assert_eq!(KNOWN_LIMIT_EVAL_QUOTED_NAME.len(), 1);
    assert_eq!(PROBE_EARLIER_GUARD.len(), 4);
    for &input in PROBE_REJECTS {
        let text = command(input);
        if known_limits.contains(&input) {
            assert!(
                path_confinement_rejection(&text, root).is_none(),
                "known limit must stay allowed: {text:?}"
            );
            continue;
        }
        let rejection = path_confinement_rejection(&text, root)
            .unwrap_or_else(|| panic!("expected rejection: {text:?}"));
        if PROBE_EARLIER_GUARD.contains(&input) {
            assert!(
                !rejection.message.contains("search-path entry"),
                "an earlier guard owns this refusal: {text:?}; got {}",
                rejection.message
            );
        } else {
            assert!(
                rejection.message.starts_with(SEARCH_PATH_PREFIX),
                "expected the search-path wording: {text:?}; got {}",
                rejection.message
            );
        }
    }
    for &input in &known_limits {
        assert!(
            PROBE_REJECTS.contains(&input),
            "known limit must come from the probe reject list: {input:?}"
        );
    }
    for &input in PROBE_EARLIER_GUARD {
        assert!(PROBE_REJECTS.contains(&input), "{input:?}");
        assert!(!known_limits.contains(&input), "{input:?}");
    }
}

#[test]
fn probe_allows_stay_allowed_except_the_pinned_rejections() {
    let fixture = fixture();
    let root = &fixture.root;
    assert_eq!(PROBE_ALLOWS.len(), 91);
    assert_eq!(PROBE_PINNED_REJECTIONS.len(), 15);
    for &input in PROBE_ALLOWS {
        let rejection = path_confinement_rejection(input, root);
        if PROBE_PINNED_REJECTIONS.contains(&input) {
            assert!(
                rejection.is_some(),
                "pinned refusal must stay refused: {input:?}"
            );
            if input == "read -p PATH line" {
                assert_search_path_rejection(input, root);
            }
        } else {
            assert!(
                rejection.is_none(),
                "expected allow: {input:?}; got {rejection:?}"
            );
        }
    }
    for &input in PROBE_PINNED_REJECTIONS {
        assert!(PROBE_ALLOWS.contains(&input), "{input:?}");
    }
}

#[test]
fn ordinary_commands_stay_allowed() {
    let fixture = ordinary_fixture();
    let root = &fixture.root;
    assert_eq!(ORDINARY_COMMANDS.len(), 104);
    assert_eq!(ORDINARY_ALREADY_REJECTED.len(), 16);
    for &input in ORDINARY_COMMANDS {
        let rejection = path_confinement_rejection(input, root);
        if ORDINARY_ALREADY_REJECTED.contains(&input) {
            let rejection = rejection
                .unwrap_or_else(|| panic!("expected the earlier guard to refuse: {input:?}"));
            assert!(
                !rejection.message.contains("search-path entry"),
                "the search-path check must add no refusal: {input:?}; got {}",
                rejection.message
            );
        } else {
            assert!(
                rejection.is_none(),
                "expected allow: {input:?}; got {rejection:?}"
            );
        }
    }
    for &input in ORDINARY_ALREADY_REJECTED {
        assert!(ORDINARY_COMMANDS.contains(&input), "{input:?}");
    }
}

#[test]
fn declarer_case_folding_options_reject_with_the_search_path_wording() {
    let fixture = fixture();
    let root = &fixture.root;
    for input in [
        "declare -l PATH=LF; evil",
        "declare -l PATH=lfx; evil",
        "declare -l PYTHONPATH=LF; python3 -c 'import evilmod'",
        "typeset -l PATH=LF; evil",
        "local -l PATH=LF; evil",
    ] {
        assert_search_path_rejection(input, root);
    }
}

#[test]
fn parent_directory_search_path_entries_reject_in_every_form() {
    let fixture = fixture();
    let root = &fixture.root;
    let outside = root.parent().expect("fixture parent").join("outside");
    let archive = outside.join("archive.zip");
    std::fs::write(&archive, "not a directory").unwrap();
    let entry = format!("/usr/..{}/sub", archive.display());
    assert!(
        std::fs::canonicalize(&entry).is_err(),
        "the absolute entry must fail canonicalization: {entry}"
    );
    for input in [
        format!("PATH={entry} evil"),
        format!("env PATH={entry} evil"),
        format!("export PATH={entry}; evil"),
        "PATH=sub/../.. evil".to_string(),
        "PYTHONPATH=sub/../.. python3 -c 'import evilmod'".to_string(),
    ] {
        assert_search_path_rejection(&input, root);
    }
}

#[test]
fn env_path_option_requires_the_exact_path_spelling() {
    let fixture = fixture();
    let root = &fixture.root;
    assert!(
        path_confinement_rejection("env --path-mode foo cmd", root).is_none(),
        "a --path-looking option must not be read as a path list"
    );
    assert_search_path_rejection("env --path /usr/bin:../outside evil", root);
    assert_search_path_rejection("env --path=../outside evil", root);
}

#[test]
fn search_path_entries_regression_corpus_matches_the_predicate() {
    let fixture = fixture();
    let root = &fixture.root;
    let outside = root.parent().expect("fixture parent").join("outside");
    let archive = outside.join("archive.zip");
    std::fs::write(&archive, "not a directory").unwrap();
    let outside_entry = format!("/usr/..{}/sub", archive.display());
    let text = std::fs::read_to_string(CORPUS_FIXTURE).expect("read issue #1425 fixture");
    let mut seen = 0usize;
    let mut known_limit_allowed = 0usize;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let case: CorpusCase = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("invalid case {line:?}: {error}"));
        seen += 1;
        let expanded = case.command.replace("<OUTSIDE>", &outside_entry);
        let rejection = path_confinement_rejection(&command(&expanded), root);
        match case.expect.as_str() {
            "reject" => {
                let rejection = rejection.unwrap_or_else(|| {
                    panic!("{}: expected rejection: {:?}", case.id, case.command)
                });
                assert!(
                    rejection.message.starts_with(SEARCH_PATH_PREFIX)
                        || rejection.message.contains("outside current workspace root"),
                    "{}: unexpected message: {}",
                    case.id,
                    rejection.message
                );
            }
            "allow" => {
                assert!(
                    rejection.is_none(),
                    "{}: expected allow: {:?}; got {rejection:?}",
                    case.id,
                    case.command
                );
                if case.known_limit {
                    known_limit_allowed += 1;
                }
            }
            other => panic!("{}: unknown expectation {other:?}", case.id),
        }
        assert!(!case.group.is_empty(), "{}: missing group", case.id);
    }
    assert!(seen >= 60, "the regression table is too small: {seen}");
    assert!(
        known_limit_allowed >= 14,
        "the known-limit allow rows must stay pinned: {known_limit_allowed}"
    );
}

const CORPUS_FIXTURE: &str = "tests/corpus/apps/bash-search-path-entries/fixtures/cases.jsonl";

#[derive(Deserialize)]
struct CorpusCase {
    id: String,
    command: String,
    expect: String,
    #[serde(default)]
    known_limit: bool,
    group: String,
}
