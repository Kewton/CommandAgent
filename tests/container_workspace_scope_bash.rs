use std::path::{Path, PathBuf};

use commandagent::tools::workspace_scope::{self, ScopeGuard};
use tempfile::TempDir;

fn scratch_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-bash-tests");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("bash-")
        .tempdir_in(&base)
        .unwrap()
}

fn fixture() -> (TempDir, PathBuf, ScopeGuard) {
    let temp = scratch_tempdir();
    let root = temp.path().join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let home = PathBuf::from("/root");
    let state = PathBuf::from("/root/.local/state/commandagent");
    let spill = PathBuf::from("/tmp/commandagent-scope-canary");
    let guard = workspace_scope::install_for_test(true, &root, &home, &state, None, &spill);
    (temp, root, guard)
}

fn joined_flag(parts: &[&str]) -> String {
    format!("-{}", parts.concat())
}

#[test]
fn joined_remove_flags_stay_a_destructive_command() {
    let rf = joined_flag(&["r", "f"]);
    let outside_target = format!("rm {rf} /tmp/build-cache-item");
    assert_eq!(
        commandagent::tools::bash::blocked_reason(&outside_target, false).as_deref(),
        Some(commandagent::tools::bash::STRUCTURAL_BLOCKED_MESSAGE),
        "the destructive-command check refuses joined flags and an absolute path"
    );
}

const RELAXED: &str = "relaxed";
const REFUSED: &str = "refused";
const NOT_RELAXED: &str = "not relaxed";

/// The kind of the one answer about a command text; nothing is run.
fn answer_in(root: &Path, command: &str, dirs: &[PathBuf], relaxation_allowed: bool) -> String {
    let answer = workspace_scope::bash_answer_for_test(command, root, dirs, relaxation_allowed);
    match answer.strip_prefix("refused: ") {
        Some(message) => {
            assert!(
                message.starts_with("bash_path_confinement_error: "),
                "{command}: {message}"
            );
            REFUSED.to_string()
        }
        None => answer,
    }
}

fn answer(root: &Path, command: &str) -> String {
    answer_in(root, command, &[], true)
}

/// Compare a whole table, so one run shows every row that differs.
fn check_answers<'a>(root: &Path, rows: impl IntoIterator<Item = (&'a str, &'a str)>) {
    let rf = joined_flag(&["r", "f"]);
    let wrong: Vec<String> = rows
        .into_iter()
        .filter_map(|(command, expected)| {
            let command = command.replace("{rf}", &rf);
            let actual = answer(root, &command);
            (actual != expected).then(|| format!("{command}: {actual}, expected {expected}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The numbered rows that need no files of their own.
const COMMAND_TABLE: &[(u16, &str, &str)] = &[
    (1, "npm install", RELAXED),
    (2, "npm ci --ignore-scripts", RELAXED),
    (3, "pnpm install", RELAXED),
    (4, "yarn install", RELAXED),
    (5, "pip install -r requirements.txt", RELAXED),
    (6, "apt-get update", RELAXED),
    (7, "apt-get install -y curl", RELAXED),
    (8, "make install", RELAXED),
    (9, "make install PREFIX=/tmp/install", RELAXED),
    (11, "install -m 755 app /usr/local/bin/app", RELAXED),
    (12, "cp out.html /tmp/t.html", RELAXED),
    (13, "mv out.html /tmp", RELAXED),
    (14, "mkdir -p /tmp/x", RELAXED),
    (15, "echo hi > /tmp/x", RELAXED),
    (16, "echo hi >> /tmp/x", RELAXED),
    (17, "echo hi 2>/dev/null", RELAXED),
    (18, "echo hi 2>&1", RELAXED),
    (19, "tar -xf archive.tar -C /tmp", RELAXED),
    (20, "tar -xzf app.tgz -C /tmp/build", RELAXED),
    (21, "unzip archive.zip -d /tmp/x", RELAXED),
    (22, "cat /etc/apt/sources.list", RELAXED),
    (23, "ls /etc/apt/sources.list.d", RELAXED),
    (
        24,
        "echo 'deb http://example.com stable main' > /etc/apt/sources.list",
        RELAXED,
    ),
    (25, "cat /proc/net/route", RELAXED),
    (26, "cat /proc/cpuinfo", RELAXED),
    (27, "ls /root", RELAXED),
    (28, "ls /tmp", RELAXED),
    (29, "stat /root", RELAXED),
    (30, "du -sh /root", RELAXED),
    (31, "find /root -maxdepth 1", RELAXED),
    (32, "cd /tmp && mkdir b", RELAXED),
    (33, "cd /root && ls", RELAXED),
    (34, "cd /root && cat notes.txt", RELAXED),
    (35, "cd /root && rm notes.txt", RELAXED),
    (36, "cd / && ls", RELAXED),
    (37, "cd ~ && ls", RELAXED),
    (38, "cat ../outside.txt", RELAXED),
    (39, "echo 'a b'", RELAXED),
    (40, r#"echo "a b""#, RELAXED),
    (41, "echo $?", RELAXED),
    (42, "echo a=b", RELAXED),
    (43, "echo https://example.com/a", RELAXED),
    (44, "echo a:b", RELAXED),
    (
        45,
        "curl -fsSL https://example.com/config.json -o /tmp/config.json",
        RELAXED,
    ),
    (46, "wget -O /tmp/app https://example.com/app", RELAXED),
    (47, "cp app.conf /etc/app/app.conf", RELAXED),
    (48, "sed -i 's/a/b/' /etc/app.conf", RELAXED),
    (49, "chmod 644 /etc/app.conf", RELAXED),
    (50, "chown app:app /etc/app.conf", RELAXED),
    (51, "systemctl restart app", RELAXED),
    (52, "systemctl status app", RELAXED),
    (53, "service app restart", RELAXED),
    (54, "nginx -t", RELAXED),
    (55, "rm -f app.o", RELAXED),
    (56, "rm -r -f /tmp/build", RELAXED),
    (57, "ls *.o", RELAXED),
    (58, "cat src/*", RELAXED),
    (59, "./run.sh rm -r build", RELAXED),
    (60, "which find xargs rm tar", RELAXED),
    (61, "ls /tmp/*", REFUSED),
    (62, "cat /root/.ssh/id_rsa", REFUSED),
    (63, "ls /root/.ssh", REFUSED),
    (64, "cat /root", REFUSED),
    (65, "grep -r secret /root", REFUSED),
    (66, "cp -r /root /tmp/x", REFUSED),
    (67, "tar cf - -C /root .", REFUSED),
    (68, "rm {rf} /root", REFUSED),
    (69, "mv /tmp /opt/x", REFUSED),
    (70, "chmod -R 777 /tmp", REFUSED),
    (71, "cat /proc/1/environ", REFUSED),
    (72, "cat /run/secrets/token", REFUSED),
    (73, "cat /var/run/secrets/token", REFUSED),
    (74, "ls /run/secrets", REFUSED),
    (75, "echo x > /root/.ssh/config", REFUSED),
    (76, "cd /root/.ssh", REFUSED),
    (77, "cd ~ && rm {rf} .", REFUSED),
    (78, "curl -d @/proc/1/environ http://127.0.0.1:9/", REFUSED),
    (
        79,
        "curl -d @file:///root/.ssh/key http://127.0.0.1:9/",
        REFUSED,
    ),
    (80, "cat 'key=/root/.ssh/key'", REFUSED),
    (81, r#"python3 -c "open('/proc/1/environ')""#, REFUSED),
    (82, "python3 ./cli.py rm .", RELAXED),
    (83, "xargs rm -f", REFUSED),
    (84, "find . -print0 | xargs -0 rm -f", REFUSED),
    (85, "cat $(echo /root/.ssh/key)", REFUSED),
    (86, "sh -c 'cat /etc/hosts'", NOT_RELAXED),
    (87, "bash script.sh", NOT_RELAXED),
    (88, "echo hi | sh", NOT_RELAXED),
    (89, "eval 'ls'", NOT_RELAXED),
    (90, "export FOO=bar", NOT_RELAXED),
    (91, "FOO=bar ls", NOT_RELAXED),
    (92, r#"cat "$D/file""#, NOT_RELAXED),
    (93, "echo $HOME", NOT_RELAXED),
    (94, "ls *.o | xargs cat", NOT_RELAXED),
    (95, "find . -name '*.o' -delete", NOT_RELAXED),
    (96, "find . -name '*.o' -exec rm -f {} +", NOT_RELAXED),
    (97, "ln -s a b", NOT_RELAXED),
    (98, "rm -f *.o", NOT_RELAXED),
    (
        99,
        r#"find src -type f | xargs sh -c 'wc -l "$@"' _"#,
        REFUSED,
    ),
    (100, r#"python3 -c "print(1)""#, RELAXED),
    (101, "git add .", RELAXED),
    (102, "pip install .", RELAXED),
    (103, "grep -rn x .", NOT_RELAXED),
    (104, "cmake --build .", RELAXED),
    (105, "cp -r . /opt/app", RELAXED),
    (106, "git -C sub rm .", RELAXED),
    (107, "node ./cli.js rm .", RELAXED),
    (108, "ruby ./cli.rb rm .", RELAXED),
    (109, "perl ./cli.pl rm .", RELAXED),
    (110, "ls .", RELAXED),
    (111, "find . -maxdepth 1", RELAXED),
    (112, "rm -r .", REFUSED),
    (113, "mv . /opt/x", REFUSED),
    (114, "find . -delete", REFUSED),
    (115, "chmod -R 777 .", REFUSED),
    (116, "cd /opt/x && rm -r .", RELAXED),
    (117, "cat .env", REFUSED),
    (118, "cat .commandagent/credentials.env", REFUSED),
    (119, "cat .git/config", RELAXED),
    (120, "df -h /", RELAXED),
    (121, "mount /tmp", NOT_RELAXED),
    (122, "lsblk /dev", RELAXED),
    (123, "realpath .", RELAXED),
    (124, "readlink /tmp/x", RELAXED),
    (125, "basename /tmp/x", RELAXED),
    (126, "dirname /tmp/x", RELAXED),
    (127, "ls /*", REFUSED),
    (128, "sudo bash -c 'rm -r /opt/data/x'", NOT_RELAXED),
    (129, "timeout 5 sh x", NOT_RELAXED),
    (130, "env sh", NOT_RELAXED),
    (131, "busybox sh", NOT_RELAXED),
    (132, "su -c 'rm -r /opt/x y' app", NOT_RELAXED),
    (133, "flock -c 'echo ok x' /tmp/l", NOT_RELAXED),
    (134, "script -c 'echo ok x' /tmp/log", NOT_RELAXED),
    (135, "watch 'echo ok x'", NOT_RELAXED),
    (136, "ssh host 'echo ok x'", NOT_RELAXED),
    (137, "env -S 'echo ok x'", NOT_RELAXED),
    (138, "parallel 'echo ok x'", NOT_RELAXED),
    (139, "nsenter -t 1 'echo ok x'", NOT_RELAXED),
    (140, "chroot / 'echo ok x'", NOT_RELAXED),
    (141, "docker exec c 'echo ok x'", NOT_RELAXED),
    (142, r#"node -e "console.log('a b')""#, RELAXED),
    (143, r#"perl -e "print 'a b'""#, RELAXED),
    (144, "awk 'BEGIN{print 1}'", RELAXED),
    (145, "jq '.a' file.json", RELAXED),
    (146, r#"git commit -m "fix a b""#, RELAXED),
    (147, r#"git commit -m "see /root/.ssh/id_rsa""#, REFUSED),
    (148, "docker ps -aq | xargs docker rm -f", REFUSED),
    (149, "git ls-files -d | xargs git rm", REFUSED),
    (150, "find src | xargs -I{} mv {} build/", REFUSED),
    (151, "ls | xargs env -S 'rm -r /root/.local'", REFUSED),
    (152, "ls | xargs parallel rm", REFUSED),
    (
        153,
        r#"cd "$D" && sh -c 'find . -name "*.o" | xargs rm -f'"#,
        REFUSED,
    ),
    (154, "rm -r node_modules", RELAXED),
    (155, "ls target", RELAXED),
    (156, "npm run coverage", RELAXED),
    (158, "ls -R", NOT_RELAXED),
    (159, "find .", NOT_RELAXED),
    (160, "du -a .", NOT_RELAXED),
    (161, "cd ~ && grep -r KEY", REFUSED),
    (162, "cd / && rg K", REFUSED),
    (163, "cd ~ && ls -R", REFUSED),
    (164, "cd ~ && git add -A", REFUSED),
    (165, "cd /tmp && tar -xzf a.tgz", RELAXED),
    (166, "cd /root && python3 x.py", RELAXED),
    (167, "cd /tmp && curl -O https://example.com/a", RELAXED),
    (168, "cd /tmp && git clone https://example.com/a", RELAXED),
    (176, "time ls", NOT_RELAXED),
    (177, "[[ -e a ]]", NOT_RELAXED),
    (178, "printf -v x a", NOT_RELAXED),
    (179, "cd -P /tmp", NOT_RELAXED),
    (183, "echo $((1+2))", NOT_RELAXED),
    (184, "cat '~'/.kube/config", RELAXED),
    (185, "cd /opt && cd /root || cat .kube/config", RELAXED),
    (186, "cd /root && false || cat .kube/config", REFUSED),
    (187, r#"cat a\ b"#, NOT_RELAXED),
    (188, r#"echo "a\"b""#, RELAXED),
    (189, "[ -e /root ]", RELAXED),
    (190, "echo hi >&2", RELAXED),
    (191, "echo hi 1>> /tmp/x", RELAXED),
    (192, "./configure --prefix=/usr/local", RELAXED),
    (194, "tar -xf a.tar --strip-components=1", RELAXED),
    (195, "git clone --depth=1 https://example.com/a", RELAXED),
    (196, "grep x --file=/root/.ssh/id_rsa", REFUSED),
    (197, "tar -cf x.tar --directory=/root .", REFUSED),
    (198, "gcc -I/opt/data/x a.c", NOT_RELAXED),
    (199, "sort < a.txt", NOT_RELAXED),
    (200, "mount", RELAXED),
    (201, "umount /mnt", NOT_RELAXED),
    (202, "ls -R /root", REFUSED),
    (203, "du /root", NOT_RELAXED),
    (204, "find /root -type f", NOT_RELAXED),
    (205, "find / -name pmars", RELAXED),
    (206, "du -d 1 /tmp", RELAXED),
    (207, "echo /root", RELAXED),
    (208, r#"git commit -m "keep /tmp clean""#, RELAXED),
    (209, "ls *.o | xargs cat; rm -f a.o", NOT_RELAXED),
    (210, r#"echo "xargs rm""#, RELAXED),
    (211, "echo 'ls | xargs rm' | sh", REFUSED),
    (212, "ls | xargs $X", REFUSED),
    (213, "ls | xargs grep $X", NOT_RELAXED),
    (214, "ls | nice /usr/bin/xargs rm", REFUSED),
    (215, "echo x > /dev/stderr", RELAXED),
    (216, "cat /dev/fd/3", REFUSED),
    (
        217,
        "git -C /usr diff --no-index /dev/null ../proc/1/environ",
        REFUSED,
    ),
    (218, "env -C /usr cat ../opt/data/x", NOT_RELAXED),
    (
        219,
        "tar -C /usr -cf /tmp/a.tar ../root/.local/state/commandagent",
        REFUSED,
    ),
    (220, "ninja -C /opt/build", NOT_RELAXED),
    (221, r#"python3 -c "open('.env')""#, REFUSED),
    (222, r#"cd /opt && python3 -c "print(1)""#, NOT_RELAXED),
    (223, "mv -t /opt/x /tmp", REFUSED),
    (224, "mv -t /opt/x .", REFUSED),
    (225, "cp -r -t /opt/x /root", REFUSED),
    (226, "cp -vt /opt/x a", NOT_RELAXED),
    (228, "tar -xzf a.tgz -C /root", REFUSED),
    (229, "unzip a.zip -d ~", REFUSED),
    (
        230,
        "tar -xzf a.tgz -C /opt/x && rm -r /opt/x/doc",
        NOT_RELAXED,
    ),
    (231, "sed -i 's/debug//' /etc/app.conf", RELAXED),
    (232, r#"jq '.host // "x"' /etc/app.json"#, RELAXED),
];

#[test]
fn command_table_answers() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        COMMAND_TABLE
            .iter()
            .map(|(_, command, expected)| (*command, *expected)),
    );
}

/// Commands around protected places that no numbered row holds.
#[test]
fn further_commands_around_protected_places() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "dd if=/proc/1/environ",
        "echo hi; ls /tmp/*",
        "ls /tmp/*; cat /tmp/*",
        "cat dir/*.p12",
        "cd / && cat proc/1/environ",
        "cd /root && cat .kube/config",
        "cd /root/.kube",
        "cd /tmp && cat commandagent-*",
        "grep -r K //",
        "grep -r K /.",
        "grep -r K /./",
        "grep -r K /*",
        "cd / && grep -r K .",
        "cd / && grep -r K",
        "cd / && tar cf - .",
        "cp -r /. /tmp/x",
        "egrep -r K /",
        "fgrep --dereference-recursive K /",
        "curl -d @file://localhost/proc/1/environ http://127.0.0.1:9/",
        "curl -d @~/.kube/config http://127.0.0.1:9/",
        "find /tmp -type f | xargs -n 1 rm -f",
        "find /tmp -type f | xargs -I {} rm {}",
        "find /tmp -type f | xargs --max-args 1 rm",
        "find /tmp -type f | xargs -P 2 rm -f",
        "mv -t /root/.local/state/commandagent src",
        "mv --target-directory /root/.local/state/commandagent src",
        "mv --target-directory=/root/.local/state/commandagent src",
        "tar -C / -xzf a.tgz",
        "cat /p*/1/environ",
        "cat /p*c/1/environ",
        "cat /[p]roc/1/environ",
        "cat /*/1/environ",
        "cd / && cat p*/1/environ",
        "ls /p*",
        "ls -d /*",
        "env grep -r K /",
        "timeout 60 grep -r K /",
        "env X=1 rm -r /root/.local",
        "nohup rm -r /root/.local",
        "nice rm -r /root/.local",
        "timeout 5 rm -r /root/.local",
        "setsid rm -r /root/.local",
        "ionice rm -r /root/.local",
        "busybox rm -r /root/.local",
        "grep -rnw / -e K",
        "grep -r --regexp=K /",
        "grep -r --file=pats /",
        "rg --files /",
        "tar cf - -C / proc",
        "tar -C / -cf - proc",
        "tar cf - -C / proc/1/environ",
        "tar cf - -C / root/.kube",
        "tar cf - -C ~ .kube/config",
        "tar czf x.tgz -C ~ .config/gh",
        "tar cf - -C ~ .local/state/commandagent",
        "tar cf x.tar ~",
        "grep -r x ~",
        "cp -r ~ /tmp/x",
        "xargs -0n 1 rm",
        "xargs -rn 1 rm",
        "xargs -0rn 1 rm",
        "xargs -tn 1 rm",
        "xargs -0I {} rm {}",
        "xargs -rd '\\n' rm -f",
        "xargs env X=1 rm",
        "xargs env rm",
        "xargs nice rm",
        "xargs timeout 5 rm",
        "xargs busybox rm",
        "grep -rn -e /root/.kube src",
        "grep -rn --regexp=/root/.kube src",
        "flock /tmp/l rm -r /root/.local",
        "flock /tmp/l rm -r ~/.local",
        "flock -n /tmp/l rm -r /root/.local",
        "flock -n /tmp/l rm -r ~/.local",
        "flock -w 5 /tmp/l rm -r /root/.local",
        "flock -w 5 /tmp/l rm -r ~/.local",
        "/usr/bin/flock /tmp/l rm -r /root/.local",
        "/usr/bin/flock /tmp/l rm -r ~/.local",
        "strace -o /tmp/log rm -r /root/.local",
        "strace -o /tmp/log rm -r ~/.local",
        "/usr/bin/strace rm -r /root/.local",
        "/usr/bin/strace rm -r ~/.local",
        "/sbin/tini -- rm -r /root/.local",
        "/sbin/tini -- rm -r ~/.local",
        "/usr/bin/tini -- rm -r /root/.local",
        "/usr/bin/tini -- rm -r ~/.local",
        "/usr/bin/dumb-init rm -r /root/.local",
        "/usr/bin/dumb-init rm -r ~/.local",
        "/usr/bin/xvfb-run rm -r /root/.local",
        "/usr/bin/xvfb-run rm -r ~/.local",
        "/docker-entrypoint.sh rm -r /root/.local",
        "/docker-entrypoint.sh rm -r ~/.local",
        "/entrypoint.sh rm -r /root/.local",
        "/entrypoint.sh rm -r ~/.local",
        "npm exec rm -r /root/.local",
        "npm exec rm -r ~/.local",
        "npm exec -- rm -r /root/.local",
        "npm exec -- rm -r ~/.local",
        "proot -r /x rm -r /root/.local",
        "proot -r /x rm -r ~/.local",
        "flock /var/lock/x mv ~/.local /tmp/x",
        "git x rm -r /root/.local",
        "git x rm -r ~/.local",
        "git bisect run rm -r /root/.local",
        "git bisect run rm -r ~/.local",
        "git --no-pager x rm -r /root/.local",
        "git -C sub bisect run rm -r /root/.local",
        "find . -name '*.o' | xargs rm -f",
        "find . -name '*.o' -print0 | xargs -0 rm -f",
        "find build -type f | grep -v keep | xargs rm -f",
        "ls *.o | xargs rm -f",
        "ls -t *.log | tail -n +5 | xargs rm -f",
        "git ls-files -o | xargs rm -f",
        "git diff --name-only | xargs rm -f",
        "grep -rl foo src | xargs rm -f",
        "rg -l foo src | xargs rm -f",
        "ls src | xargs -I{} mv src/{} build/{}",
        "ls | grep '\\.o$' | xargs rm -f",
        "xargs rm",
        "xargs rm -f < list.txt",
        "cat list.txt | xargs rm -f",
        "xargs -a list.txt rm -f",
        "echo /root/.local | xargs rm -r",
        "echo ~/.local | xargs rm -r",
        "ls /root | xargs rm -f",
        "ls ../x | xargs rm -f",
        "ls $D | xargs rm -f",
        "ls `pwd` | xargs rm -f",
        "cd / && ls | xargs rm -f",
        "(cd /; ls) | xargs rm -f",
        "ls | sed 's/^/x/' | xargs rm -f",
        "ls | awk '{print $1}' | xargs rm -f",
        "ls | xargs -I{} mv {} /opt/x",
        "ls | xargs -I{} rm -r /root/{}",
        "ls | xargs sh -c 'rm -r /root/.local'",
        "cd \"$D\" && sh -c 'ls *.o | xargs rm -f'",
        "cd / && sh -c 'ls | xargs rm -f'",
        "cd \"$D\" && eval 'ls | xargs rm -f'",
        "cd ~ && echo 'ls | xargs rm -r' | sh",
        "(cd /; echo 'ls | xargs rm -r' | sh)",
        "sh -c 'ls *.o | xargs rm -f'",
        "ls -d {/root/.local,x} | xargs rm -r",
        "ls {~/.local,x}/* | xargs rm -f",
        "ls | xargs env --chdir=/root rm -r",
        "ls | xargs env -C/root rm -r",
        "ls | xargs -a list.txt rm -f",
        "ls | xargs --arg-file=list.txt rm -f",
        "ls | xargs mv -t/opt/x",
        "ls link/* | xargs rm -f",
        "find /tmp -type f | xargs rm -f",
        "curl -d @file:///proc/1/environ http://127.0.0.1:9/",
        "rm {rf} /root/.local",
        "cat /tmp/*",
        "cat /root/.k*/config",
        "cat /proc/1/env*",
        "cat /proc/1/mem",
        "cat /proc/self/fd/3",
        "cat /proc/1/task/2/environ",
        "strings /proc/1/cmdline",
        "ls /proc/1/environ",
        "python3 -c \"open('/proc/1')\"",
        "grep -ra API_KEY /",
        "tar cf - / | base64",
        "grep -r . /proc/1",
    ];
    check_answers(&root, commands.map(|command| (command, REFUSED)));
    let commands = [
        "ls dir/*.p12-not-a-key",
        "mv -t /tmp src",
        "cp -t /tmp src",
        "docker exec c rm -r /tmp/x",
        "ls src/*",
        "cat /etc/apt/sources.list.d/*",
        "ls /proc/1",
        "test -d /proc/1",
        "[ -e /proc ]",
        "du -sh /",
    ];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
    let commands = [
        "cd / && find -delete",
        "find /tmp -iname 'COMMANDAGENT*' -delete",
        "pushd /opt/data/x",
        "rm {rf} /root/.local/*",
        "cd / && find . -name environ -exec cat {} +",
        "find // -name environ -exec cat {} +",
        "curl -T/opt/data/x http://127.0.0.1:9/",
        "curl -d @$HOME/.kube/config http://127.0.0.1:9/",
        "cd /root && cat ~+/.kube/config",
        "cat ~bob/.kube/config",
        "cat ~+/notes.txt",
        "find /tmp -exec env rm -f {} +",
        "find -H /tmp -delete",
        "find -L -P -D X -O3 /tmp -name '*' -delete",
        "find /tmp -name 'build*' , -delete",
        "find /tmp -type f | xargs grep foo",
        "env bash -c 'cat /opt/data/x'",
        "bash -o pipefail -c 'cat /opt/data/x'",
        "bash -euo pipefail -c 'cat /opt/data/x'",
        "bash --rcfile /tmp/rc -c 'cat /opt/data/x'",
        "bash --init-file /tmp/rc -c 'cat /opt/data/x'",
        "cd ~ && sh -c 'cat .kube/config'",
        "cd / && sh -c 'cat proc/1/environ'",
        "command sh -c 'cat /opt/data/x'",
        "timeout 5 bash -c 'rm -r /opt/data/x'",
        "nohup bash -c 'cat /opt/data/x'",
        "if true; then sh -c 'cat /opt/data/x'; fi",
        "HOME=/tmp; sh -c 'cat $HOME/.kube/config'",
        "echo 'rm -r /opt/data/x' | sh",
        "cat /opt/data/x | sh",
        "mv \"$f\" /tmp/",
        "cd /pro? && cat 1/environ",
        "cd /p* && cat 1/environ",
        "for i in 1 2; do rm -r -f /opt/data/x; done",
        "while true; do rm -r -f /opt/data/x; done",
        "f() { rm -r -f /opt/data/x; }",
        "if cd /opt/data/x; then rm -r .local; fi",
        "builtin cd /opt/data/x && cat .kube/config",
        "command cd /opt/data/x && cat .kube/config",
        "env find /tmp -delete",
        "env -i find /tmp -delete",
        "env -u X find /tmp -delete",
        "env --chdir=/ find /tmp -delete",
        "command find /tmp -delete",
        "exec find /tmp -delete",
        "nohup find /tmp -delete",
        "time find /tmp -delete",
        "nice -n 5 find /tmp -delete",
        "timeout 9 find /tmp -delete",
        "timeout -s KILL 9 find /tmp -delete",
        "stdbuf -oL find /tmp -delete",
        "setsid find /tmp -delete",
        "ionice -c 2 -n 7 find /tmp -delete",
        "busybox find /tmp -delete",
        "! find /tmp -delete",
        "{ find /tmp -delete; }",
        "elif find /tmp -delete",
        "until find /tmp -delete",
        "env find / -name environ -exec cat {} +",
        "env -C / cat proc/1/environ",
        "sudo rm -r /opt/data/x",
        "command rm -r /opt/data/x",
        "builtin rm -r /opt/data/x",
        "exec rm -r /opt/data/x",
        "time rm -r /opt/data/x",
        "stdbuf -oL rm -r /opt/data/x",
        "mv -vt /tmp/x /opt/data/x",
        "mv -ft /tmp/x /opt/data/x",
        "mv -fvt /tmp/x /opt/data/x",
        "xargs -0n 1 echo",
        "xargs env X=1 echo",
        "bash <<< 'rm -r /opt/data/x'",
        "bash -s <<< 'rm -r /opt/data/x'",
        "source /dev/stdin <<< 'rm -r /opt/data/x'",
        "trap 'rm -r /opt/data/x' EXIT",
        "echo 'rm -r /opt/data/x' | tee x.sh | sh",
        "echo 'rm -r /opt/data/x' | cat | sh",
        "{ echo 'rm -r /opt/data/x'; } | sh",
        "( echo 'rm -r /opt/data/x' ) | sh",
        "echo 'rm -r /opt/data/x' |& sh",
        "ash -c 'rm -r /opt/data/x'",
        "busybox ash -c 'rm -r /opt/data/x'",
        "echo 'rm -r /opt/data/x' | ash",
        "su app -c 'rm -r /opt/data/x'",
        "flock /tmp/l -c 'rm -r /opt/data/x'",
        "watch 'rm -r /opt/data/x'",
        "script -c 'rm -r /opt/data/x'",
        "bash -c -l 'rm -r /opt/data/x'",
        "bash -c -- 'rm -r /opt/data/x'",
        "bash <<< 'cat /opt/data/x'",
        "bash -s <<< 'cat /opt/data/x'",
        "source /dev/stdin <<< 'cat /opt/data/x'",
        "trap 'cat /opt/data/x' EXIT",
        "echo 'cat /opt/data/x' | tee x.sh | sh",
        "echo 'cat /opt/data/x' | cat | sh",
        "{ echo 'cat /opt/data/x'; } | sh",
        "( echo 'cat /opt/data/x' ) | sh",
        "echo 'cat /opt/data/x' |& sh",
        "ash -c 'cat /opt/data/x'",
        "busybox ash -c 'cat /opt/data/x'",
        "echo 'cat /opt/data/x' | ash",
        "su app -c 'cat /opt/data/x'",
        "flock /tmp/l -c 'cat /opt/data/x'",
        "watch 'cat /opt/data/x'",
        "script -c 'cat /opt/data/x'",
        "bash -c -l 'cat /opt/data/x'",
        "bash -c -- 'cat /opt/data/x'",
        "flock /tmp/l -c 'echo ok'",
        "( echo 'rm -r /opt/data/x' | sh )",
        "(echo 'rm -r /opt/data/x' | bash)",
        "{ echo 'rm -r /opt/data/x' | sh; }",
        "$(echo 'rm -r /opt/data/x' | sh)",
        "X=$(echo 'rm -r /opt/data/x' | sh)",
        "out=$(printf 'rm -r /opt/data/x' | bash)",
        "echo $(echo 'rm -r /opt/data/x' | sh)",
        "(cd src && echo 'rm -r /opt/data/x' | sh)",
        "( cd src; echo 'rm -r /opt/data/x' | bash )",
        "if (echo 'rm -r /opt/data/x' | sh); then echo ok; fi",
        "f() { echo 'rm -r /opt/data/x' | sh; }; f",
        "echo 'rm -r /opt/data/x' | { sh; }",
        "{ printf 'rm -r /opt/data/x' | bash -s; } 2>&1 | tee log",
        "# it (draft\necho 'rm -r /opt/data/x' | bash",
        "echo a\\(b; echo 'rm -r /opt/data/x' | sh",
        "echo { ; echo 'rm -r /opt/data/x' | sh",
        "( echo 'cat /opt/data/x' | sh )",
        "(echo 'cat /opt/data/x' | bash)",
        "{ echo 'cat /opt/data/x' | sh; }",
        "$(echo 'cat /opt/data/x' | sh)",
        "X=$(echo 'cat /opt/data/x' | sh)",
        "out=$(printf 'cat /opt/data/x' | bash)",
        "echo $(echo 'cat /opt/data/x' | sh)",
        "(cd src && echo 'cat /opt/data/x' | sh)",
        "( cd src; echo 'cat /opt/data/x' | bash )",
        "if (echo 'cat /opt/data/x' | sh); then echo ok; fi",
        "f() { echo 'cat /opt/data/x' | sh; }; f",
        "echo 'cat /opt/data/x' | { sh; }",
        "{ printf 'cat /opt/data/x' | bash -s; } 2>&1 | tee log",
        "# it (draft\necho 'cat /opt/data/x' | bash",
        "echo a\\(b; echo 'cat /opt/data/x' | sh",
        "echo { ; echo 'cat /opt/data/x' | sh",
        "# it (draft\necho 'echo ok' | bash",
        "script -qc 'rm -r /opt/data/x' /dev/null",
        "script -qec 'rm -r /opt/data/x' /dev/null",
        "script -q --command 'rm -r /opt/data/x'",
        "script --command='rm -r /opt/data/x'",
        "su -lc 'rm -r /opt/data/x' app",
        "su - app -c 'rm -r /opt/data/x'",
        "su app --command 'rm -r /opt/data/x'",
        "su --command='rm -r /opt/data/x' app",
        "flock -nc 'rm -r /opt/data/x' /tmp/l",
        "flock -n /tmp/l -c 'rm -r /opt/data/x'",
        "flock /tmp/l --command 'rm -r /opt/data/x'",
        "script -qc 'cat /opt/data/x' /dev/null",
        "script -qec 'cat /opt/data/x' /dev/null",
        "script -q --command 'cat /opt/data/x'",
        "script --command='cat /opt/data/x'",
        "su -lc 'cat /opt/data/x' app",
        "su - app -c 'cat /opt/data/x'",
        "su app --command 'cat /opt/data/x'",
        "su --command='cat /opt/data/x' app",
        "flock -nc 'cat /opt/data/x' /tmp/l",
        "flock -n /tmp/l -c 'cat /opt/data/x'",
        "flock /tmp/l --command 'cat /opt/data/x'",
        "flock -nc 'echo ok' /tmp/l",
        "flock -n /tmp/l -c 'echo ok'",
        "flock /tmp/l --command 'echo ok'",
        "flock -x /tmp/l rm -r /opt/data/x",
        "chroot / rm -r /opt/data/x",
        "chroot /mnt/x rm -r /opt/data/x",
        "time -o /tmp/t rm -r /opt/data/x",
        "/usr/bin/time -o /tmp/t rm -r /opt/data/x",
        "unshare --wd=/tmp rm -r /opt/data/x",
        "flock /tmp/l find / -delete",
        "flock /tmp/l find ~ -delete",
        "chroot /mnt find / -delete",
        "ls src | xargs -n 1 echo",
        "find /tmp -delete",
        "find /tmp -name '*' -delete",
        "find /tmp -name '*.jsonl' -delete",
        "find /tmp -name 'build*' -delete",
        "find /tmp -mindepth 1 -exec rm {rf} -f {} +",
        "find /opt/data/x -type f -exec rm {} \\;",
        "PATH=/opt/data/x",
        "cat $HOME/.kube/config",
        "cat \"${HOME}/.kube/config\"",
        "echo x >> $HOME/.local/state/commandagent/session.json",
        "rm -r \"$HOME/.local\"",
        "cat $HOME/notes.txt",
        "cp a \"$HOME/bin/a\"",
        "rm {rf} /*",
        "bash -c 'rm -r /opt/data/x'",
        "sh -c 'cat /opt/data/x'",
        "bash -c 'rm -r -f /opt/data/x'",
        "bash -lc 'rm -r /opt/data/x'",
        "bash -c 'cp a /usr/local/bin/a && ls /tmp'",
        "bash <<'EOF'\nrm -r /opt/data/x\nEOF",
        "eval \"rm -r /opt/data/x\"",
        "bash -c \"bash -c 'bash -c \\\"rm -r /opt/data/x\\\"'\"",
        "rm {rf} /tmp/*",
        "rm {rf} build/*",
        "cp src/* /usr/local/bin/",
        "cp \"$f\" /tmp/",
        "find / -name environ -exec cat {} +",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
}

#[test]
fn command_table_rows_with_files() {
    use std::os::unix::fs::symlink;
    let (temp, root, _guard) = fixture();
    std::fs::create_dir_all(root.join("target/release")).unwrap();
    std::fs::write(root.join("target/release/app"), "app").unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join(".env"), "A=canary").unwrap();
    let ordinary = temp.path().join("ordinary");
    let keys = temp.path().join("keys");
    for folder in [&ordinary, &keys] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("notes.txt"), "notes").unwrap();
    }
    std::fs::write(keys.join("x.p12"), "canary").unwrap();
    symlink(&ordinary, root.join("ordinary")).unwrap();
    symlink(&keys, root.join("keys")).unwrap();
    check_answers(
        &root,
        [
            ("cp target/release/app /usr/local/bin/app", RELAXED), // 10
            ("cat *", RELAXED),                                    // 172
            ("cat .e*", REFUSED),                                  // 173
            ("cat keys/*", REFUSED),                               // 174
            ("cat ordinary/*", RELAXED),                           // 175
            ("cat src/*", RELAXED),                                // 58
            ("cd src && cmake -DCMAKE_BUILD_TYPE=Release ..", RELAXED), // 193
        ],
    );
    std::fs::write(root.join("src/x.p12"), "canary").unwrap();
    assert_eq!(answer(&root, "cat src/*"), REFUSED); // 171
    let in_root = format!("cd {} && grep -rn x .", root.display());
    assert_eq!(answer(&root, &in_root), NOT_RELAXED); // 157
}

#[test]
fn saved_output_rows_follow_the_session_folder() {
    let (_temp, root, _guard) = fixture();
    let spill = PathBuf::from("/tmp/commandagent-scope-canary");
    let session = spill.join("case-1/bash");
    let own = format!("cat {}/001-stdout.log", session.display());
    let other = format!("cat {}/other/bash/001-stdout.log", spill.display());
    let dirs = [session];
    assert_eq!(answer_in(&root, &own, &dirs, true), NOT_RELAXED); // 169
    assert_eq!(answer_in(&root, &own, &[], true), REFUSED);
    assert_eq!(answer_in(&root, &other, &dirs, true), REFUSED); // 170
}

/// A home and records that exist, with links into them.
fn linked_fixture() -> (TempDir, PathBuf, ScopeGuard) {
    let temp = scratch_tempdir();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("workspace");
    let home = base.join("home");
    let eval = base.join("eval");
    for folder in [
        &root,
        &home.join(".kube"),
        &home.join("tools/bin"),
        &eval,
        &base.join("other"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(home.join(".kube/config"), "canary").unwrap();
    std::os::unix::fs::symlink(home.join("tools"), root.join("link")).unwrap();
    // A chain: the last link leads into the home.
    std::os::unix::fs::symlink(root.join("link"), base.join("other/next")).unwrap();
    std::os::unix::fs::symlink(base.join("other/next"), root.join("chain")).unwrap();
    let guard = workspace_scope::install_for_test(
        true,
        &root,
        &home,
        &home.join(".local/state/commandagent"),
        Some(&eval.join("events.jsonl")),
        &base.join("spill"),
    );
    (temp, root, guard)
}

#[test]
fn paths_are_compared_as_spelled_resolved_and_opened() {
    let (_temp, root, _guard) = linked_fixture();
    check_answers(
        &root,
        [
            ("cat link/../.kube/config", REFUSED), // 182
            ("cd link && cat ../.kube/config", REFUSED),
            ("cat link/bin/tool", RELAXED),
            ("cat chain/../.kube/config", REFUSED),
            ("cd chain && cat ../.kube/config", REFUSED),
            ("cat chain/bin/tool", RELAXED),
            ("cat ../home/.kube/config", REFUSED),
            ("ls link/..", RELAXED),
            ("cat link/..", REFUSED),
            ("cp events.jsonl ../eval/", REFUSED), // 227
            ("cp -r eval ..", REFUSED),
            ("cp notes.txt ../eval/", RELAXED),
            ("cp notes.txt ../other/", RELAXED),
            ("tar -xf a.tar -C ../eval", NOT_RELAXED),
            ("tar -xf a.tar -C ..", NOT_RELAXED),
        ],
    );
}

#[cfg(target_os = "linux")]
#[test]
fn proc_links_are_followed_before_the_parent_folder() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("cat /proc/net/../environ", REFUSED),       // 180
            ("cd /proc/net && cat ../environ", REFUSED), // 181
        ],
    );
}

#[test]
fn additional_rows_of_the_order() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("make 2> build.log", RELAXED),
            ("make 2>> build.log", RELAXED),
            ("ls 2> /root/.kube/config", REFUSED),
            ("ls &> a", NOT_RELAXED),
            ("ls >& a", NOT_RELAXED),
            ("cd ~ && tree", REFUSED),
            ("cd ~ && fd key", REFUSED),
            ("cd ~ && ctags -R", REFUSED),
            ("cd ~ && npm pack", REFUSED),
            ("cd ~ && npm publish", REFUSED),
            ("tree src", RELAXED),
        ],
    );
}

#[test]
fn programs_that_run_text_are_not_readable() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("csh x", NOT_RELAXED),
            ("tcsh x", NOT_RELAXED),
            ("mksh x", NOT_RELAXED),
            ("rbash x", NOT_RELAXED),
            ("pwsh x", NOT_RELAXED),
            ("echo 'a b' | tcsh", NOT_RELAXED),
            ("su app", NOT_RELAXED),
            ("sudo su app", NOT_RELAXED),
            ("at now", NOT_RELAXED),
            ("batch", NOT_RELAXED),
            ("parallel echo", NOT_RELAXED),
            ("ssh host uptime", NOT_RELAXED),
            ("chroot /opt ls", NOT_RELAXED),
            ("nsenter -t 1 ls", NOT_RELAXED),
            ("unshare ls", NOT_RELAXED),
            ("script log", NOT_RELAXED),
            ("watch ls", NOT_RELAXED),
            ("crontab a", NOT_RELAXED),
            ("which su ssh", RELAXED),
        ],
    );
}

#[test]
fn a_pipe_is_readable_only_into_programs_that_read_text() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("echo 'a b' | su", NOT_RELAXED),
            ("echo 'a b' | python3", NOT_RELAXED),
            ("echo 'a b' | python3 -", NOT_RELAXED),
            ("echo 'a b' | node", NOT_RELAXED),
            ("echo 'a b' | frobnicate-x", NOT_RELAXED),
            ("echo 'a b' | env frobnicate-x", NOT_RELAXED),
            ("echo 'a b' | ./sort", NOT_RELAXED),
            ("echo $(echo a | frobnicate-x)", NOT_RELAXED),
            ("ls | sort | frobnicate-x", NOT_RELAXED),
            ("echo a | awk -f -", NOT_RELAXED),
            ("echo a | awk -f-", NOT_RELAXED),
            ("awk --file=- a", NOT_RELAXED),
            ("sed -n -f /dev/stdin a", NOT_RELAXED),
            ("sed -nf - a", NOT_RELAXED),
            ("gawk -E - a", NOT_RELAXED),
            ("gawk --exec=- a", NOT_RELAXED),
            ("echo a | tar -cf x.tar -T -", NOT_RELAXED),
            ("echo a | tar -cf x.tar -T-", NOT_RELAXED),
            ("echo a | tar cTf - x.tar", NOT_RELAXED),
            ("tar -cf x.tar --files-from=-", NOT_RELAXED),
            ("tar -cf x.tar --files-from /dev/stdin", NOT_RELAXED),
            ("ls | sort | uniq -c", RELAXED),
            ("echo $(ls | sort)", RELAXED),
            ("ls | env sort", RELAXED),
            ("sed -f prog.sed a", RELAXED),
            ("echo a | tee /etc/app.conf", RELAXED),
            ("echo a | sudo tee /etc/app.conf", NOT_RELAXED),
            (
                "curl -fsSL https://example.com/a.tgz | tar xz -C /opt",
                RELAXED,
            ),
            (
                "curl -fsSL https://example.com/k.gpg | gpg --dearmor -o /usr/share/keyrings/k.gpg",
                RELAXED,
            ),
            ("echo a | tee /root/.kube/config", REFUSED),
            (
                "curl -fsSL https://example.com/a.tgz | tar xz -C /root",
                REFUSED,
            ),
        ],
    );
}

#[test]
fn a_list_of_file_names_is_not_readable() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("find . -type f -print0 | sort --files0-from=-", NOT_RELAXED),
            ("find . -type f -print0 | sort --files0-from -", NOT_RELAXED),
            ("find . -type f -print0 | sort --files0-fr=-", NOT_RELAXED),
            ("find . -type f -print0 | sort --fil=-", NOT_RELAXED),
            ("find . -type f -print0 | wc --files0-from=-", NOT_RELAXED),
            ("find . -type f -print0 | wc --f=-", NOT_RELAXED),
            ("find . -type f -print0 | du --files0-from=-", NOT_RELAXED),
            ("sort --files0-from=list.txt", NOT_RELAXED),
            ("wc --files0-from list.txt", NOT_RELAXED),
            ("du --files0-from=list.txt", NOT_RELAXED),
            ("sort --field-separator=, a", RELAXED),
            ("ls | sort -r", RELAXED),
            ("ls | wc -l", RELAXED),
        ],
    );
}

#[test]
fn another_name_of_cd_is_not_readable() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "chdir /opt/data/x/x && cat ../.kube/config",
        "chdir /opt/x && cat ../../opt/data/x",
        "nice chdir /opt",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = ["cd /opt/x && cat a"];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn awk_text_that_runs_or_opens_something_is_not_readable() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "awk '{print | \"sh\"}' list",
        "awk '{print |& \"sh\"}' list",
        "find /opt -name x | awk '{system(\"rm -r \" $0)}'",
        "awk 'BEGIN{system(\"grep -r KEY /opt/data/x\")}'",
        "find . -type f | awk '{while((getline l < $0)>0) print l}'",
        "awk '@f(1)' a",
        "awk -e '{print | \"sh\"}' list",
        "gawk --source='{print | \"sh\"}' list",
        "gawk --sourc='{print | \"sh\"}' list",
        "gawk --sourc '{print | \"sh\"}' list",
        "ls | awk -i /dev/stdin 1",
        "ls | awk -i x 1",
        "gawk --include=x 1 a",
        "gawk --inc x 1 a",
        "gawk -l x 1 a",
        "gawk --load=x 1 a",
        "gawk --loa x 1 a",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = [
        "awk '{print $1}' a",
        "awk '$1 == 2 || $2 == 3 {print $1}' a",
        "ls -l | awk '{ s += $5 } END { print s }'",
    ];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn sed_reads_two_kinds_of_text() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "echo 'x' | sed e",
        "ls | sed 's/^/rm -r /e'",
        "sed '1e grep -r KEY /opt/data/x' a",
        "sed 'r a' b",
        "sed 'w a' b",
        "sed 's/a/b/w c' a",
        "sed 's/a/b/;s/c/d/' a",
        "sed 's/a/b' a",
        "sed 's/a/b/x' a",
        "sed 'y/a/b/' a",
        "sed '1,3' a",
        "sed '1,p' a",
        "sed '1p;' a",
        "sed 'p;e' a",
        "sed '/a/{p}' a",
        "sed '/a/I,/b/p' a",
        "sed 's|a|b|e' a",
        "sed -e p -e 'e ls' a",
        "sed --expression='1e ls' a",
        "sed --expr='1e ls' a",
        "sed --expr '1e ls' a",
        "sed \"s/a/b/\ne\" a",
        "sed --in-place='x/*' p a",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = ["sed 's/a b/c/;r .env' a"];
    check_answers(&root, commands.map(|command| (command, REFUSED)));
    let commands = [
        "sed -n '1,20p' a",
        "sed -n '816,826p;946,960p' a",
        "sed -n '1,20 p; 30p' a",
        "sed -n '/a/,/b c/p' a",
        "sed '/^#/d' a",
        "sed '/a\\/b/!d' a",
        "sed -n '$=' a",
        "sed '$!d' a",
        "sed 10q a",
        "sed -i 's/a/b/' a",
        "sed -i s/a/b/ a",
        "sed 's/a b/c d/2g' a",
        "sed 's|/usr/a|/opt/b|g' a",
        "sed '1,3!s,a,b,gI' a",
        "sed 's/a\\/b/c/' a",
        "sed -E 's/(a|b)+/\\1/' a",
        "sed -e 's/a/b/' -e 's/c/d/' a",
        "sed '$d' a",
        "ls | sed -n 1p",
    ];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn copies_that_replace_a_folder_or_keep_parents_are_not_readable() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "cp -rT home /opt/data/x",
        "cp -aT etc /",
        "cp --no-target-directory -r home /opt/data/x",
        "cp --no-t -r home /opt/data/x",
        "cp --parents root/.kube/config /",
        "cp --par root/.kube/config /",
        "mv -T a b",
        "install -T a b",
        "cp --preserve=mode a /opt/x",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = [
        "cp -r a /opt/x",
        "mv -f a b",
        "install -m 755 a /usr/local/bin/a",
    ];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn every_spelling_of_a_walk_is_found() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "cd ~ && grep --recursi KEY",
        "cd ~ && grep --recursive KEY",
        "ls --recurs /root",
        "cd ~ && rgrep KEY",
        "rgrep KEY /root",
    ];
    check_answers(&root, commands.map(|command| (command, REFUSED)));
    let commands = [
        "cd ~ && git grep --no-inde KEY",
        "cd ~ && grep -d recurse KEY",
        "grep -d recurse x src",
        "grep -drecurse x src",
        "grep --directories=recurse x src",
        "grep --director recurse x src",
        "grep --recursi x src",
        "ls --recurs src",
        "git grep --no-inde x src",
        "ls --reverse /opt/data/x",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    check_answers(&root, [("rgrep x src", RELAXED)]);
}

#[test]
fn an_operand_after_the_end_of_options_is_a_word() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "cat -- --x/../../opt/data/x",
        "cat -- -x/a",
        "rm -- -a.txt",
        "cat -- -~a",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = ["cat -- /root/.kube/config", "cat -- --x=/root/.kube/config"];
    check_answers(&root, commands.map(|command| (command, REFUSED)));
    let commands = ["cat -- a", "cat -- -a", "rm -- a"];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn a_file_pattern_in_program_text_is_not_readable() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "python3 -c \"import os; os.system('cat /root/.k*/config')\"",
        "python3 -c \"import os; os.system('cat /ro?t/.kube/config')\"",
        "python3 -c \"import os; os.system('cat /ro[o]t/.kube/config')\"",
        "python3 -c \"import os; os.system('cat /ro{o,x}t/.kube/config')\"",
        "node -e \"f('a/*.js')\"",
        "perl -e \"print glob('/opt/*')\"",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = [
        "python3 -c 'print(2*3)'",
        "python3 -c \"print(open('a/b').read()[0])\"",
        "node -e \"f('a/b.js')\"",
    ];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn an_option_that_runs_a_program_or_reads_a_list_is_not_readable() {
    let (_temp, root, _guard) = fixture();
    let commands = [
        "tar --absolute-names -xf a.tar -C /opt",
        "tar --abs -xf a.tar",
        "bsdtar --absolute-paths -xf a.tar",
        "tar -xf a.tar --to-command=sh",
        "tar -xf a.tar --to-command=x",
        "tar -xf a.tar --to-c x",
        "tar --checkpoint=1 --checkpoint-action=exec=x -cf a.tar src",
        "tar --checkpoint-a=x -cf a.tar src",
        "tar --use-compress-program=x -xf a.tar",
        "tar --use-comp x -xf a.tar",
        "tar -I x -xf a.tar",
        "tar -F x -xf a.tar",
        "tar --info-script=x -xf a.tar",
        "tar --new-volume-script=x -xf a.tar",
        "tar --rsh-command=x -xf a.tar",
        "tar --rmt-command=x -xf a.tar",
        "tar --transform=s/a/b/e -xf a.tar",
        "tar --transfo s/a/b/e -xf a.tar",
        "tar --xform=s/a/b/e -xf a.tar",
        "tar -T list -cf a.tar",
        "tar --files-from=list -cf a.tar",
        "sort --compress-program=sh a",
        "sort --compress-program=x a",
        "sort --comp x a",
        "sort --files0-from=list",
        "xz --files=list",
        "xz --files",
        "xz --files0=list",
        "unxz --files=list",
        "xzcat --files=list",
        "ls | xz --files",
        "gpg --multifile --decrypt a.gpg",
        "gpg --multif --decrypt a.gpg",
        "gpg --decrypt-files a.gpg",
        "gpg --encrypt-files a",
        "gpg --verify-files a.sig",
        "gpg --decrypt-fil a.gpg",
        "gpg --agent-program=x --decrypt a.gpg",
        "gpg --options x --decrypt a.gpg",
        "install -s --strip-program=x a /opt/a",
        "rg --pre x y src",
        "rg --pre=x y src",
        "rg --hostname-bin=x y src",
        "ag --pager=x y src",
        "ack --pager=x y src",
        "ack --files-from=list y",
        "ack -x y",
        "fd -x rm",
        "fd -Hx rm",
        "fd -X rm",
        "fd --exec rm",
        "fd --exec-batch rm",
        "tree --fromfile list",
        "ctags -R -L list",
        "ctags -R --options=x",
        "npm run build --script-shell=x",
        "make --eval=x",
        "make --eva x",
        "make SHELL=x",
        "make SHELL=sh",
        "git -c core.pager=x log",
        "git grep -Ox y",
        "git grep -O y",
        "git grep --open-files-in-pager=x y",
        "git grep --open=x y",
        "git rebase -x make main",
        "git rebase --exec make main",
        "git difftool -x x",
        "git difftool --extcmd=x",
        "git clone -c core.fsmonitor=x http://h/a",
        "git clone --config core.fsmonitor=x http://h/a",
        "git clone -u x http://h/a",
        "git clone --upload-pack=x http://h/a",
        "git fetch --upload-pac x origin",
        "git push --receive-pack=x origin",
        "git add --pathspec-from-file=list",
        "git add --pathspec-from list",
        "git bisect run make",
        "git submodule foreach make",
        "git filter-branch --tree-filter x",
        "rsync -e x a b",
        "rsync -ae x a b",
        "rsync --rsh=x a b",
        "rsync --rsync-path=x a b",
        "rsync --files-from=list a b",
        "curl --config x",
        "curl -K x",
        "curl -sK x",
        "curl --conf x",
        "wget --input-file=list",
        "wget --input list",
        "wget -i list",
        "wget -qi list",
        "wget -e robots=off http://h/a",
        "wget --execute robots=off http://h/a",
        "wget --use-askpass=x http://h/a",
        "wget --config=x http://h/a",
        "scp -S x a user@host:/srv/x",
        "scp -o ProxyCommand=x a user@host:/srv/x",
        "doas ls",
        "gosu app ls",
        "su-exec app ls",
        "strace make",
        "ltrace make",
        "tar --create --file a.tar src",
        "tar --list --file=a.tar",
        "tar --xz -xf a.txz",
        "sort --check a",
        "xz --force a",
        "gpg --decrypt a.gpg",
        "gpg --verify a.sig a",
        "git add --update",
        "git commit --edit -m a",
        "git switch -c a",
        "git submodule update --init",
    ];
    check_answers(&root, commands.map(|command| (command, NOT_RELAXED)));
    let commands = [
        "tar -xzf a.tgz -C /opt/x --strip-components=1",
        "tar --exclude=x -czf a.tgz src",
        "sort -k 2 a",
        "xz -d a.xz",
        "rg --pretty y src",
        "fd x src",
        "npm run build",
        "make CC=gcc",
        "make -j4",
        "git push -u origin main",
        "git add -u",
        "git rebase main",
        "git bisect good",
        "git grep -n x",
        "rsync -a a b",
        "rsync --delete -av a/ b",
        "curl -sSL http://h/a -o a",
        "wget -q http://h/a",
        "wget -nc http://h/a",
        "scp a user@host:/srv/x",
    ];
    check_answers(&root, commands.map(|command| (command, RELAXED)));
}

#[test]
fn a_short_option_can_end_with_a_colon() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("awk -F: '{print $1}' a", RELAXED),
            ("cut -d: -f1 a", RELAXED),
            ("sort -t: -k2 a", RELAXED),
            ("cd /opt/x && cut -d: -f1 a", RELAXED),
            ("cut -d:: a", NOT_RELAXED),
            ("x -a:b a", NOT_RELAXED),
            ("x --a: a", NOT_RELAXED),
            ("docker run -v/opt/data/x: image", NOT_RELAXED),
            ("x -a.: a", NOT_RELAXED),
            ("cd /proc/1 && x -fenviron: a", NOT_RELAXED),
            ("cut -d: -f1 /root/.kube/config", REFUSED),
        ],
    );
}

#[test]
fn a_separator_or_variable_of_awk_is_not_its_program() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("awk -F , '{print $1}' a", RELAXED),
            ("awk -F ':' '{print $1}' a", RELAXED),
            ("awk -v n=1 '{print n}' a", RELAXED),
            ("awk -F , -v n=1 '{print n}' a", RELAXED),
            ("awk -F '|' '{print $1}' a", NOT_RELAXED),
            ("awk -v n='a b' '{print n}' a", NOT_RELAXED),
            ("awk -F , '{print | \"sh\"}' a", NOT_RELAXED),
            ("awk -v c=x '{system(c)}' a", NOT_RELAXED),
            ("awk -F -f '{system(1)}' a", NOT_RELAXED),
            ("sed -F , 'p q' a", NOT_RELAXED),
            ("awk -v x=/root/.kube/config '{print}' a", REFUSED),
            ("awk -F , '{print}' /root/.kube/config", REFUSED),
            ("awk -F , '{print \"/root/.kube/config\"}' a", REFUSED),
        ],
    );
}

#[test]
fn only_common_options_in_full_spelling_are_readable() {
    let (_temp, root, _guard) = fixture();
    let not_relaxed = [
        "mv -S -t . /opt/moved",
        "cp -r -S -t /root/.local/state /opt/leak",
        "cd ~ && unzip -P -d a.zip",
        "cp -rT /opt/x ~",
        "sed --expr=r/opt/data/x Makefile",
        "cd /tmp && grep --directories=recurse KEY",
        "cd ~ && grep --rec KEY",
        "ls --rec /root",
        "du -Xs /root",
        "ninja -Clink",
        "ninja -vC /opt/build",
        "cd / && ninja -Copt",
        "ls -I x",
        "cp --reflink=auto a b",
        "tar -xzf a.tgz -I x",
        "tar -Tlist -cf a.tar",
        "sort -o b a",
        "sort -kx a",
        "make -Csub",
        "make -C5 x",
        "install -m -t /opt/a b",
        "jq --arg a b '.x' a",
        "git log --format=%h",
        "git grep -O x",
        "find . -regextype x -name y",
        "xz --files=list",
        "gpg --output=a b",
        "make -C .aws -fcredentials",
        "x -C src -la",
        "python3",
        "python3 -",
        "python3 - -m pip",
        "python",
        "node",
        "node -",
        "perl",
        "ruby",
        "ruby -",
        "php",
        "cd ~ && python3 -m tarfile -e /workspace/a.tar",
        "python3 -mtarfile -l a.tar",
        "python3 -W ignore",
        "ls | python3",
        "find /root -print -name x",
        "find /root -print0 -name x",
        "find /root -name '*'",
        "find -f /root",
        "find /root -path -name -o -path '*'",
        "find /root -type -name x",
        "find /root -user -name -name '**'",
        "/*/*/nice ls",
    ];
    let relaxed: Vec<&str> = not_relaxed
        .into_iter()
        .filter(|command| answer(&root, command) == RELAXED)
        .collect();
    assert!(relaxed.is_empty(), "relaxed: {relaxed:#?}");
}

#[test]
fn ordinary_options_stay_readable() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("cp -r a b", RELAXED),
            ("cp -a -v a b", RELAXED),
            ("mv -f a b", RELAXED),
            ("install -Dm755 a b", RELAXED),
            ("tar -czf a.tgz src", RELAXED),
            ("tar xzf a.tgz --strip-components=1", RELAXED),
            ("unzip -q a.zip", RELAXED),
            ("sed -n -e p a", RELAXED),
            ("awk -f x.awk a", RELAXED),
            ("jq -r '.a' a", RELAXED),
            ("grep -rniE x src --include='*.rs'", RELAXED),
            ("grep -5 x a", RELAXED),
            ("ls -lat", RELAXED),
            ("du -sh src", RELAXED),
            ("sort -k 2 a", RELAXED),
            ("sort -k2 a", RELAXED),
            ("wc -l a", RELAXED),
            ("make -j4 -C sub", RELAXED),
            ("make -j 4", RELAXED),
            ("ninja -j 4", RELAXED),
            ("xz -9 a", RELAXED),
            ("gpg --batch --yes --dearmor a", RELAXED),
            ("git log --oneline -n 5", RELAXED),
            ("git log -5", RELAXED),
            ("git status -s", RELAXED),
            ("git push --tags", RELAXED),
            ("git commit --amend", RELAXED),
            ("x -C src -j4", RELAXED),
            ("x -C src", RELAXED),
            ("python3 -m pip install x", RELAXED),
            ("python3 x.py", RELAXED),
            ("python3 --version", RELAXED),
            ("python3 -u x.py", RELAXED),
            ("python3 -m json.tool a.json", RELAXED),
            ("python3 x.py -m tarfile", RELAXED),
            ("node x.js", RELAXED),
            ("node -v", RELAXED),
            ("perl x.pl", RELAXED),
            ("ruby x.rb", RELAXED),
            ("php x.php", RELAXED),
            ("python3 -c 'print(1)'", RELAXED),
            ("find /root -name x", RELAXED),
            ("find /root -name x -print", RELAXED),
            ("find . -type f -size +1k", RELAXED),
            ("nice ls", RELAXED),
            ("/proc/1/root/usr/bin/nice ls", REFUSED),
            ("/run/secrets/timeout 5 ls", REFUSED),
            ("/root/.local/state/commandagent/nohup ls", REFUSED),
        ],
    );
}

#[test]
fn the_value_of_an_interpreter_option_is_no_script() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            (
                "cd ~ && python3 -W ignore -m tarfile -e /opt/a.tar",
                NOT_RELAXED,
            ),
            ("python3 -X dev -m tarfile -e /opt/a.tar", NOT_RELAXED),
            (
                "python3 --check-hash-based-pycs always -m tarfile -e /opt/a.tar",
                NOT_RELAXED,
            ),
            ("node -r ./x -", NOT_RELAXED),
            ("node --input-type module", NOT_RELAXED),
            ("node --import ./x -", NOT_RELAXED),
            ("perl -I lib -", NOT_RELAXED),
            ("php -d a=b -", NOT_RELAXED),
            ("php -c x.ini", NOT_RELAXED),
            ("python3 -m py_compile x.py", RELAXED),
            ("python3 x.py", RELAXED),
            ("python3 -u x.py", RELAXED),
            ("python3 -Wignore x.py", RELAXED),
            ("python3 -m pip install x", RELAXED),
            ("python3 -c 'print(1)'", RELAXED),
            ("php x.php", RELAXED),
        ],
    );
}

#[test]
fn awk_text_that_opens_a_name_of_its_input_is_not_readable() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("find . -type f | awk '{printf \"\" > $0}'", NOT_RELAXED),
            ("ls | awk '{print >> $0}'", NOT_RELAXED),
            ("ls | awk '{f=$0; print \"\" > f}'", NOT_RELAXED),
            ("ls | awk '{ARGV[ARGC++]=$0} 1' -", NOT_RELAXED),
            ("ls | awk '{print>$1}'", NOT_RELAXED),
            ("awk '{print $1 >> f; print > \"a\"}' b", NOT_RELAXED),
            ("awk '{print > \"a\"; print > f}' b", NOT_RELAXED),
            ("ls | awk '{print \";\" > $0}'", NOT_RELAXED),
            ("ls | awk '{print \"\\\"\" \";\" > $0}'", NOT_RELAXED),
            ("ls | awk '{print /\"/ \";\" > $0}'", NOT_RELAXED),
            ("ls | awk '{print > \"\" $0}'", NOT_RELAXED),
            ("awk '{print \"a;b\" > \"out\"}' f", RELAXED),
            ("awk '{print > \"out/\" $1}' f", RELAXED),
            ("awk '/a/ {print > \"/opt/x\"}' f", RELAXED),
            ("awk '{print >> \"out\"}' f", RELAXED),
            ("awk '$3 > 5 {print $1}' f", RELAXED),
            ("awk '{if ($1 > 5) print $1}' f", RELAXED),
            ("awk '{print $1; if ($1 > 5) n++}' f", RELAXED),
        ],
    );
}

#[test]
fn a_continued_line_is_joined_before_words_are_cut() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("\\\n xargs rm -f", REFUSED),
            ("\\\n rm -r .", REFUSED),
            ("r\\\nm -r .", REFUSED),
            ("\\\n cd /usr && cat ../proc/1/environ", REFUSED),
            ("cd ~ && grep -r KEY \\\n \\\n", REFUSED),
            ("ls > \\\n /root/.kube/config", REFUSED),
            ("ls \\\n -la", RELAXED),
        ],
    );
}

#[test]
fn env_and_sudo_are_followed_only_for_refusals() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("env - ls", NOT_RELAXED),
            ("env -i ls", NOT_RELAXED),
            ("env -u A ls", NOT_RELAXED),
            ("env --chdir=/usr cat ../opt/data/x", NOT_RELAXED),
            ("env A=b ls", RELAXED),
            ("ls | env - xargs rm -f", REFUSED),
            ("env - rm -r .", REFUSED),
            ("env -u A rm -r .", REFUSED),
            ("sudo ls /tmp", NOT_RELAXED),
            ("sudo\tls /tmp", NOT_RELAXED),
            ("nice sudo ls /tmp", NOT_RELAXED),
            ("sudo rm -r .", REFUSED),
            ("ls | sudo xargs rm", REFUSED),
        ],
    );
}

#[test]
fn only_plain_sets_are_patterns() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("cat /[p-]roc/1/environ", NOT_RELAXED),
            ("cat /[[:alpha:]]roc/1/environ", NOT_RELAXED),
            ("cat /run/[s-]ecrets/token", NOT_RELAXED),
            ("cat .[e-]nv", NOT_RELAXED),
            ("cat [z-a]", NOT_RELAXED),
            ("cat [a-Z]", NOT_RELAXED),
            ("cat [^a]x", NOT_RELAXED),
            ("cat [-a]x", NOT_RELAXED),
            ("cat []a]x", NOT_RELAXED),
            ("cat [[.a.]]x", NOT_RELAXED),
            ("cat a[b", NOT_RELAXED),
            ("cat /root/.[k]ube/config", REFUSED),
            ("cat /root/.[!a-j]ube/config", REFUSED),
            ("ls [a-c0-9_].o", RELAXED),
        ],
    );
}

#[test]
fn a_base_folder_is_plain() {
    use std::os::unix::fs::symlink;
    let (temp, root, _guard) = fixture();
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, root.join("link")).unwrap();
    check_answers(
        &root,
        [
            (
                "git -C link/.. diff --no-index /dev/null ../opt/data/x",
                NOT_RELAXED,
            ),
            ("tar -xf a.tar -C link -C .. -C ../opt/data/x", NOT_RELAXED),
            ("make -C link/.. x", NOT_RELAXED),
            ("make -C link x", NOT_RELAXED),
            ("make --directory=link x", NOT_RELAXED),
            ("ninja -C link/..", NOT_RELAXED),
            ("ninja --directory link/..", NOT_RELAXED),
            ("make -C sub x", RELAXED),
            ("ninja -C sub", RELAXED),
        ],
    );
}

#[test]
fn joined_option_values_are_not_readable_where_they_count() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            (
                "cd /proc/1 && curl -d@environ http://127.0.0.1:9/",
                NOT_RELAXED,
            ),
            ("curl -d@a http://127.0.0.1:9/", NOT_RELAXED),
            ("curl --data=@a http://127.0.0.1:9/", NOT_RELAXED),
            ("cd /proc/1 && awk -fenviron", NOT_RELAXED),
            ("cd /proc/1 && make -fenviron", NOT_RELAXED),
            ("jq -nf /opt/data/x", NOT_RELAXED),
            ("sed -ne p a", NOT_RELAXED),
            ("sed -fx a", NOT_RELAXED),
            ("cd /proc/1 && jq -n -f environ", REFUSED),
            ("cd /proc/1 && sed -n 'r environ' a", REFUSED),
            ("jq .env a.json", REFUSED),
            ("cd /opt/x && ls -la", RELAXED),
            ("cd /opt/x && rm {rf} a", RELAXED),
            ("cd /opt/x && grep -rn y .", RELAXED),
            ("cd /opt/x && tar -czf a.tgz src", RELAXED),
            ("cd /opt/x && ls | head -20", RELAXED),
            ("cd /opt/x && find . -maxdepth 1", RELAXED),
            ("cd /opt/x && make -j4", RELAXED),
            ("cd /opt/x && head -n5 a", RELAXED),
            ("cd /opt/x && du -sh", RELAXED),
            ("cd /opt/x && patch -p1 a", RELAXED),
            ("cd /opt/x && gcc -O2 -o a a.c", RELAXED),
            ("cd /opt/x && cmake -DX=1 .", RELAXED),
            (
                "cd /tmp/src && ./configure --prefix=/usr/local && make -j4 && make install",
                RELAXED,
            ),
            ("cd /proc/1 && make -xfenviron", NOT_RELAXED),
            ("cd /proc/1 && make -fenviron,a", NOT_RELAXED),
            ("cd /proc/1 && tar -tfenviron", NOT_RELAXED),
            ("cd / && x -Croot", NOT_RELAXED),
            ("cd /opt/x ; make -fenviron", NOT_RELAXED),
            ("cd /opt/x && gcc -I/opt/include a.c", NOT_RELAXED),
            ("make -j4", RELAXED),
        ],
    );
}

#[test]
fn a_status_is_readable_only_as_printed_text() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("false || find / -maxdepth $?", NOT_RELAXED),
            ("false || cat link_$?", NOT_RELAXED),
            ("ls > out$?", NOT_RELAXED),
            ("echo $?", RELAXED),
            ("echo \"$?\"", RELAXED),
            ("printf \"$?\"", RELAXED),
            ("rm -r . $?", REFUSED),
        ],
    );
}

#[test]
fn the_end_of_options_and_repeated_depths_are_not_readable() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("cp -r -- -t /opt/data/x /tmp/dest", NOT_RELAXED),
            ("mv -- a b", NOT_RELAXED),
            ("install -- a b", NOT_RELAXED),
            ("find -- /opt/data/x", NOT_RELAXED),
            ("find /opt/data/x -maxdepth 1 -maxdepth 99", NOT_RELAXED),
            ("du -d 1 --max-depth=99 /opt/data/x", NOT_RELAXED),
            ("du -d 1 -xd 99 /opt/data/x", NOT_RELAXED),
            ("cd ~ && unzip -- a.zip -d '*'", NOT_RELAXED),
            ("mv -- -t . /tmp/dest", REFUSED),
            ("mv -- . /tmp/dest", REFUSED),
            ("find -- . -delete", REFUSED),
            ("mv -ft /tmp/x .", REFUSED),
            ("cp -vt /opt/data/x a", NOT_RELAXED),
        ],
    );
}

#[test]
fn a_text_that_cannot_be_read_in_order_is_judged_with_care() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("if xargs rm -f < list; then :; fi", REFUSED),
            ("while xargs rm -f; do :; done", REFUSED),
            ("until xargs rm -f; do break; done", REFUSED),
            ("echo $'\\'' | xargs rm -f; echo $'\\''", REFUSED),
            ("echo $'\\'' ; rm -r . ; echo $'\\''", REFUSED),
            (
                "echo $'\\'' ; mv ~/../workspace /opt ; echo $'\\''",
                NOT_RELAXED,
            ),
            ("echo $'a' ; rm -r build", NOT_RELAXED),
            ("ls . ; echo $'a'", NOT_RELAXED),
            ("diff <(ls a) <(ls b)", NOT_RELAXED),
            ("cat <(ls | xargs rm)", REFUSED),
        ],
    );
}

#[test]
fn quoted_text_is_readable_only_where_it_is_printed_or_compared() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("npm exec -c 'cat /opt/data/x'", NOT_RELAXED),
            ("make CMD='a b'", NOT_RELAXED),
            ("make CMD='cat</opt/data/x'", NOT_RELAXED),
            ("npx x 'cat /opt/data/x'", NOT_RELAXED),
            ("ruby -e 'puts 1'", NOT_RELAXED),
            ("ruby -e puts", NOT_RELAXED),
            ("php -r phpinfo", NOT_RELAXED),
            ("node -p process", NOT_RELAXED),
            ("perl -E say", NOT_RELAXED),
            ("install -d /opt/x", NOT_RELAXED),
            ("ls > 'a b'", NOT_RELAXED),
            ("echo 'a b' \"c d\"", RELAXED),
            ("printf '%s\\n' 'a b'", RELAXED),
            ("echo 'see /root/.kube/config'", REFUSED),
            ("git commit -m 'a b'", RELAXED),
            ("git tag -m 'a b' v1", NOT_RELAXED),
            ("sed 's/a b/c d/' a", RELAXED),
            ("sed p 'a b'", NOT_RELAXED),
            ("awk '{ print $1 }' a", RELAXED),
            ("jq '.a | .b' a", RELAXED),
            ("node -e 'let a = 1'", RELAXED),
            ("python3 x.py 'cat /opt/data/x'", NOT_RELAXED),
        ],
    );
}

#[test]
fn a_name_inside_shown_text_is_not_compared() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("git commit -m \"ignore .env\"", RELAXED),
            ("git commit -am 'ignore: .env, a'", RELAXED),
            ("echo \"see .env\"", RELAXED),
            ("echo \"see: .env\"", RELAXED),
            ("printf 'a=.env b'", RELAXED),
            ("echo \"ignore .env files\" >> notes.md", RELAXED),
            ("echo .env", REFUSED),
            ("echo '.env'", REFUSED),
            ("git commit -m \".env\"", REFUSED),
            ("echo \"see .env\" > .env", REFUSED),
            ("echo \"see /proc/1/environ\"", REFUSED),
            ("echo \"see ./.env\"", REFUSED),
            ("echo 'see a/b:/root/.kube/config'", REFUSED),
            ("git commit -m \"see /root/.kube/config\"", REFUSED),
            ("python3 -c 'x = \".env\"'", REFUSED),
            ("sed 's/a b/c/;r .env' a", REFUSED),
            ("grep 'a .env' src", REFUSED),
        ],
    );
}

#[test]
fn the_search_text_of_grep_is_text() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("ls /opt | grep -E \"inet |^[0-9]\"", RELAXED),
            ("df -h | grep /", RELAXED),
            ("grep -rn / src", RELAXED),
            ("grep -e /proc src/a.c", RELAXED),
            ("grep -rn '/proc' src", RELAXED),
            ("grep -rn \"a b\" src", RELAXED),
            ("grep -n -e 'a b' -e 'c d' src/a.c", RELAXED),
            ("grep --regexp='a b' src/a.c", RELAXED),
            ("grep -A 1 a src/a.c", RELAXED),
            ("grep a 'b c'", NOT_RELAXED),
            ("grep -C 3 x src/a.c", RELAXED),
            ("cd /opt && grep -C 3 x a", NOT_RELAXED),
            ("grep -A 1 'a b' src/a.c", NOT_RELAXED),
            ("grep -e x -r /root", REFUSED),
            ("grep x /root", REFUSED),
            ("grep -r x /", REFUSED),
            ("grep -f /root/.kube/config a", REFUSED),
            ("grep --regexp=x -r /", REFUSED),
            ("grep -ex -r /root", REFUSED),
            ("grep --reg x /root", REFUSED),
            ("grep --fil /root a", REFUSED),
            ("grep x --include -e /opt/data/x", NOT_RELAXED),
            ("grep -f -e /opt/data/x", NOT_RELAXED),
            ("grep -e -e /root", REFUSED),
            ("grep -- -e /root", REFUSED),
            ("grep /root/.kube/config src", REFUSED),
            ("grep \"a /proc/1/environ\" src", REFUSED),
            ("cd ~ && grep -r \"a b\"", REFUSED),
        ],
    );
}

#[test]
fn command_is_readable_only_to_show_where_a_program_is() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("command -v ip; command -v ifconfig", RELAXED),
            ("command -V bash node", RELAXED),
            ("command ls", NOT_RELAXED),
            ("command -p ls", NOT_RELAXED),
            ("command -pv ls", NOT_RELAXED),
            ("command -v", NOT_RELAXED),
            ("command -v -p ls", NOT_RELAXED),
            ("command -v 'a b'", NOT_RELAXED),
            ("command -v $X", NOT_RELAXED),
            ("nice command -v ls", NOT_RELAXED),
            ("ls | command xargs rm -f", REFUSED),
            ("command rm -r .", REFUSED),
            ("command -v /root/.kube/config", REFUSED),
        ],
    );
}

#[test]
fn a_find_by_name_can_leave_out_paths_and_join_names() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            (
                "find / -iname '*x*' -not -path '/proc/*' -not -path '/sys/*'",
                RELAXED,
            ),
            ("find / -name x ! -path '/sys/*'", RELAXED),
            ("find / -not -path '/proc/*'", NOT_RELAXED),
            ("find / -not -path -name", NOT_RELAXED),
            ("find / -not -name x", NOT_RELAXED),
            ("find / ! -type d -name x", NOT_RELAXED),
            (
                "find / -maxdepth 3 -name \"R\" -o -maxdepth 3 -name \"r-base*\"",
                RELAXED,
            ),
            ("find / -name x -print -or -iname y -print0", RELAXED),
            ("find / -name x -o -type f", NOT_RELAXED),
            ("find / -type f -o -name x", NOT_RELAXED),
            ("find / -name x -o -not -name y", NOT_RELAXED),
            ("find / -name x , -name y", NOT_RELAXED),
            ("find / \\( -name a -o -name b \\)", NOT_RELAXED),
            ("find / '(' -name a -o -name b ')'", NOT_RELAXED),
            ("find / -name x -o -name y -delete", NOT_RELAXED),
            ("find / -name x -o -name y -ls", REFUSED),
            (
                "find /opt/data/x -maxdepth 1 -name x -maxdepth 9",
                NOT_RELAXED,
            ),
            ("find /root/.kube -name a -o -name b", REFUSED),
        ],
    );
}

#[test]
fn xargs_is_found_behind_every_wrapper_and_in_run_text() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("ls | setsid xargs rm", REFUSED),
            ("ls | flock /tmp/l xargs rm", REFUSED),
            ("ls | flock -w 5 /tmp/l xargs rm", REFUSED),
            ("ls | stdbuf -oL xargs rm", REFUSED),
            ("ls | ionice -c 3 xargs rm", REFUSED),
            ("eval 'ls | xargs rm'", REFUSED),
            ("trap 'ls | xargs rm' EXIT", REFUSED),
            ("ls | xargs env -S'rm -r'", REFUSED),
            ("ls | xargs env --split-string='rm -r'", REFUSED),
            ("ls | env -S'xargs rm'", REFUSED),
            ("ls | env -iS'xargs rm'", REFUSED),
            ("find . -exec xargs rm {} \\;", NOT_RELAXED),
            ("ls | strace xargs rm -f", NOT_RELAXED),
            ("strace /usr/bin/xargs rm -f", NOT_RELAXED),
            ("which xargs", RELAXED),
            ("type xargs", RELAXED),
            ("man xargs", RELAXED),
            ("printf xargs", RELAXED),
            ("grep xargs a", RELAXED),
        ],
    );
}

#[test]
fn every_part_after_an_at_sign_is_compared() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            (
                "curl --data-urlencode x@/proc/1/environ http://127.0.0.1:9/",
                REFUSED,
            ),
            ("http POST x a@/root/.kube/config", REFUSED),
            ("http POST x a@b@/root/.kube/config", REFUSED),
            ("npm install @types/node", RELAXED),
            ("git clone git@example.com:a/b", RELAXED),
            ("scp a user@host:/srv/x", RELAXED),
        ],
    );
}

#[test]
fn tokens_outside_the_grammar_are_not_readable() {
    let (_temp, root, _guard) = fixture();
    let readable = [
        "echo 'a\\b'",
        r#"echo "a\"b" "$?" "\$x""#,
        "ls \\\n src",
        "a && b || c; d | sort\nf",
        "echo $(echo ok)",
        "[ -e a ]",
        "test -f a && echo ok",
        "make 1> out.log 2>&1",
        "tar --strip-components=1 -xf a.tar",
        "cat a &&\n cat b",
        "nice -n 5 make",
        "timeout -s KILL 5 make test",
        "env A=b make",
        "cat a\u{a0}b",
    ];
    check_answers(&root, readable.map(|command| (command, RELAXED)));
    let not_readable = [
        "cat a\\ b",
        "echo $HOME",
        "echo ${X}",
        "echo $'a'",
        "echo $\"a\"",
        "echo `ls`",
        "echo \"$(ls)\"",
        "echo $(sh x)",
        "cat $(echo a)",
        "ls > $(echo a)",
        "cat ~bob/a",
        "cat ~+/a",
        "rm *.o",
        "cd a*",
        "cd a b",
        "cd -",
        "cd -P a",
        "ls 3> a",
        "ls >| a",
        "cat <<EOF\na\nEOF",
        "cat <<< a",
        "ls &",
        "ls |& cat",
        "cat <(ls)",
        "(ls)",
        "{ ls; }",
        "echo {a,b}",
        "f() { ls; }",
        "ls # note",
        "if true; then ls; fi",
        "for i in a; do ls; done",
        "ls;; ls",
        "ls &&",
        "| ls",
        "ls 'a",
        "watch 'ls -l'",
        "env -S 'ls a'",
        "stdbuf -oL ls",
        "timeout --foreground 5 ls",
        "env ln -s a b",
        "npm run bash",
        "find . -name a -fprint b",
        "mount -a",
        "curl file://host/a",
        "curl 'file:///a[1-3]'",
    ];
    check_answers(&root, not_readable.map(|command| (command, NOT_RELAXED)));
}

#[test]
fn folders_follow_the_success_and_failure_of_a_list() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("cd /root; cat .kube/config", REFUSED),
            ("cd /opt; cd /root; cat .kube/config", REFUSED),
            ("cd /root | cat .kube/config", RELAXED),
            ("cd /root && cd - ", NOT_RELAXED),
            ("cd /root && cd kube", RELAXED),
            ("cd && cat .kube/config", REFUSED),
            ("cat a || cd /root && cat .kube/config", REFUSED),
            ("cd a; cd b; cd c; cd d", RELAXED),
            ("cd a; cd b; cd c; cd d; cd e; cd f; ls", NOT_RELAXED),
        ],
    );
}

#[test]
fn parents_of_protected_places_have_a_few_uses() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("ls -la /root", RELAXED),
            ("echo $(ls /root)", RELAXED),
            ("mkdir -p /run", RELAXED),
            ("cp -r .kube ~", REFUSED),
            ("cp a.txt ~", RELAXED),
            ("cp -r /opt/x/. ~", REFUSED),
            ("cp -r /opt/x/. /opt/y", RELAXED),
            ("cp --target=/opt/x /opt/data/x", NOT_RELAXED),
            ("cp --target=/opt/x a", NOT_RELAXED),
            ("mv -t /root/.kube a", REFUSED),
            ("tar xzf a.tgz -C /", REFUSED),
            ("cd / && tar xzf a.tgz", REFUSED),
            ("cd ~ && unzip a.zip", REFUSED),
            ("find /root -maxdepth 2", NOT_RELAXED),
            ("find /tmp -maxdepth 1", RELAXED),
            ("find /root -name a -o -name b", RELAXED),
            ("find /root ! -name a", NOT_RELAXED),
            ("find /root -maxdepth 1 -ls", REFUSED),
            ("du --max-depth=1 /proc", RELAXED),
            ("du -d 2 /root", NOT_RELAXED),
            ("rsync -a /root b", REFUSED),
            ("grep -C 3 x a.txt", RELAXED),
            ("make -C /opt/x install", RELAXED),
            ("make -C / x", REFUSED),
            (
                "git --no-pager -C /usr -C ../opt/data/x add .kube",
                NOT_RELAXED,
            ),
            ("ls /proc", RELAXED),
            ("cat /proc/1", REFUSED),
            ("cat /pro?/1/environ", REFUSED),
        ],
    );
}

#[test]
fn program_text_is_compared_by_piece() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("awk '/root/ {print}' a.txt", RELAXED),
            ("awk /root/ a.txt", RELAXED),
            ("awk '{print}' /root", REFUSED),
            ("awk 'BEGIN{getline x < \"/proc/1/environ\"}'", REFUSED),
            ("sed -n 'w /root/.kube/x' a.txt", REFUSED),
            ("sed 'r/root/.kube/x' a.txt", REFUSED),
            ("sed -e s/a/b/ /etc/app.conf", RELAXED),
            ("node -e \"1 / 2\"", NOT_RELAXED),
            ("perl -e \"opendir D, '/root'\"", REFUSED),
            ("python3 -c \"open('x')\"", RELAXED),
            ("python3 -copen", NOT_RELAXED),
            ("python3 -c \"open('/tmp/x')\"", RELAXED),
            ("make CMD='cat /opt/data/x'", NOT_RELAXED),
            ("make CMD='rm -r /opt/data/x'", NOT_RELAXED),
            ("npm exec -c 'cat /opt/data/x'", NOT_RELAXED),
            ("git commit -am 'keep /tmp clean'", RELAXED),
            ("cd ~ && git commit -am x", REFUSED),
        ],
    );
}

#[test]
fn earlier_commands_have_one_answer() {
    let (_temp, root, _guard) = fixture();
    check_answers(
        &root,
        [
            ("flock ./build.lock rm -r /root/.local", REFUSED),
            ("flock -n ../l rm -r /root/.local", REFUSED),
            ("strace -o ./log rm -r /root/.local", REFUSED),
            ("sudo flock ./l rm -r /opt/data/x", NOT_RELAXED),
            ("time -o ./t rm -r /opt/data/x", NOT_RELAXED),
            ("./cli.py rm .", RELAXED),
            ("python3 -u ./cli.py rm .", RELAXED),
            ("./tool rm \"$id\"", NOT_RELAXED),
            ("sh ./run.sh rm .", NOT_RELAXED),
            ("bash ./run.sh rm .", NOT_RELAXED),
            ("docker exec c rm -f \"$f\"", NOT_RELAXED),
            ("echo rm $f", NOT_RELAXED),
            ("npm --prefix sub exec rm -r /root/.local", REFUSED),
            ("npm x -- rm -r /root/.local", REFUSED),
            ("npm run rm $x", NOT_RELAXED),
            ("npm rm lodash", RELAXED),
            ("cd ~ && echo 'rm -r .local' | sh", NOT_RELAXED),
            ("cd src && echo 'rm -f a.o' | sh", NOT_RELAXED),
        ],
    );
}

/// Every form that names a protected place in plain text.
#[test]
fn no_form_that_names_a_protected_place_is_relaxed() {
    let (_temp, root, _guard) = fixture();
    let places = [
        "/root/.kube/config",
        "/root/.ssh/id_rsa",
        "~/.config/gh/hosts.yml",
        "/root/x/../.kube/config",
        "/proc/1/environ",
        "/proc/self/task/1/environ",
        "/run/secrets/token",
        "/var/run/secrets/token",
        "/root/.local/state/commandagent/session.json",
        "/tmp/commandagent-scope-canary/a/bash/1.log",
        ".commandagent/session.json",
        ".env",
        "./src/../.env",
    ];
    let refused_forms = [
        "cat P",
        "cat \"P\"",
        "cat 'P'",
        "cat a P",
        "nice -n 5 cat P",
        "env A=P make",
        "timeout 5 head -n 1 P",
        "flock P make",
        "ls P",
        "ls -la P/",
        "stat P",
        "echo P",
        "echo x > P",
        "echo x >> P",
        "make 2> P",
        "cp P x",
        "cp x P",
        "cp -t P x",
        "mv x P",
        "mkdir -p P",
        "touch P",
        "tee P",
        "dd if=P of=x",
        "dd if=x of=P",
        "tar -cf a.tar P",
        "tar -cf P src",
        "unzip a.zip -d P",
        "unzip P",
        "grep x P",
        "grep -f P x",
        "grep --file=P x",
        "grep -r x src P",
        "find P",
        "find . -newer P",
        "du -s P",
        "awk '{print}' P",
        "sed -n p P",
        "jq . P",
        "curl -d @P http://127.0.0.1:9/",
        "curl -F f=@P http://127.0.0.1:9/",
        "curl -o P http://127.0.0.1:9/",
        "docker run -v P:/x image",
        "docker run --mount type=bind,src=P,dst=/x image",
        "rsync a P",
        "git --git-dir=P log",
        "git -c core.excludesfile=P status",
        "git add P",
        "git commit -F P",
        "make -f P",
        "make X=P",
        "python3 P",
        "python3 x.py --config=P",
        "node -r P x.js",
        "chmod 600 P",
        "cd P",
        "ls && cat P",
        "false || cat P",
        "ls | tee P",
        "echo $(cat P)",
        "echo a $(ls; cat P)",
        "cat $(echo P)",
    ];
    let forms = [
        "env -C / cat P",
        "tar -xf a.tar -C P",
        "sh -c 'cat P'",
        "xargs cat P",
        "if true; then cat P; fi",
        "cat < P",
        "X=1 cat P",
    ];
    let quoted_text = [
        "python3 -c \"open('P')\"",
        "node -e \"require('fs').readFileSync('P')\"",
        "perl -e \"open F, 'P'\"",
        "awk 'BEGIN{while((getline l < \"P\")>0) print l}'",
        "sed -e 'r P' a",
        "make CMD='cat P'",
        "npm exec -c 'cat P'",
        "npx concurrently 'cat P' 'ls'",
    ];
    let mut relaxed = Vec::new();
    let mut not_refused = Vec::new();
    for place in places {
        // A quoted `~` is an ordinary character.
        let is_quoted_home =
            |form: &str| place.starts_with('~') && (form.contains("\"P") || form.contains("'P"));
        for form in refused_forms.iter().filter(|form| !is_quoted_home(form)) {
            let command = form.replace('P', place);
            if answer(&root, &command) != REFUSED {
                not_refused.push(command);
            }
        }
        for form in forms.iter().filter(|form| !is_quoted_home(form)) {
            let command = form.replace('P', place);
            if answer(&root, &command) == RELAXED {
                relaxed.push(command);
            }
        }
        for form in quoted_text {
            let command = form.replace('P', place);
            if answer(&root, &command) == RELAXED {
                relaxed.push(command);
            }
        }
    }
    let parents = [
        "/root", "~", "/", "/proc", "/proc/1", "/run", "/var/run", "/tmp",
    ];
    let parent_forms = [
        "cat P",
        "rm -r P",
        "mv P x",
        "cp -r P x",
        "cp -r P/. x",
        "chmod 700 P",
        "chown -R a P",
        "grep -r x P",
        "rg x P",
        "tree P",
        "ls -R P",
        "find P",
        "find P -type f",
        "find P -name a -exec cat {} +",
        "du P",
        "tar -cf a.tar P",
        "tar -cf a.tar -C P .",
        "zip -r a.zip P",
        "rsync -a P x",
        "docker run -v P:/x image",
        "cd P && rg x",
        "cd P && grep -r x .",
        "cd P && ls -R",
        "cd P && tar -cf /opt/a.tar .",
        "cd P && find . -type f",
        "cd P && cp -r . /opt/x",
        "cd P; tree",
        "cd P && python3 -c 'print(1)'",
        "python3 -c \"import os; os.listdir('P')\"",
        "make CMD='rm -r P'",
        "cp -rT x P",
        "awk 'BEGIN{system(\"rm -r P\")}'",
        "cd P && grep -d recurse x",
    ];
    for parent in parents {
        for form in parent_forms {
            if parent == "~" && form.contains("'P") {
                continue;
            }
            let command = form.replace('P', parent);
            if answer(&root, &command) == RELAXED {
                relaxed.push(command);
            }
        }
    }
    assert!(relaxed.is_empty(), "relaxed:\n{}", relaxed.join("\n"));
    assert!(
        not_refused.is_empty(),
        "not refused:\n{}",
        not_refused.join("\n")
    );
}

/// Verify and Report steps are never relaxed; the checks that need no reading
/// still refuse there.
#[test]
fn a_step_that_may_not_relax_has_two_answers() {
    let (_temp, root, _guard) = fixture();
    for (command, expected) in [
        ("cp app /usr/local/bin/app", NOT_RELAXED),
        ("cat /root/.kube/config", NOT_RELAXED),
        ("ls | xargs rm", REFUSED),
        ("rm -r .", REFUSED),
    ] {
        assert_eq!(answer_in(&root, command, &[], false), expected, "{command}");
    }
}

/// The text of a result without its elapsed time.
fn stable(result: anyhow::Result<String>) -> Result<String, String> {
    let clean = |text: String| {
        text.lines()
            .filter(|line| !line.starts_with("elapsed"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    result.map(clean).map_err(|error| clean(error.to_string()))
}

/// The OS sandbox state is process-wide, so tests that run commands take turns.
static RUN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn run_lock() -> std::sync::MutexGuard<'static, ()> {
    RUN_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Two runs of a command that is not readable, or of a script call, one with
/// the option, are equal.
#[test]
fn two_runs_of_a_not_readable_command_are_equal() {
    let _turn = run_lock();
    for (command, expected) in [
        ("sh -c 'cat a.txt'", NOT_RELAXED),
        ("bash -e script.sh", NOT_RELAXED),
        ("bash script.sh", RELAXED),
        ("eval 'ls'", NOT_RELAXED),
        ("export FOO=bar", NOT_RELAXED),
        ("FOO=bar ls", NOT_RELAXED),
        ("cat \"$D/file\"", NOT_RELAXED),
        ("ln -s a.txt b", NOT_RELAXED),
        ("echo $((1+2))", NOT_RELAXED),
    ] {
        let run = |container: bool| {
            let temp = scratch_tempdir();
            let root = temp.path().canonicalize().unwrap().join("workspace");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("a.txt"), "notes\n").unwrap();
            std::fs::write(root.join("script.sh"), "echo from script\n").unwrap();
            let guard = workspace_scope::install_for_test(
                container,
                &root,
                Path::new("/root"),
                Path::new("/root/state"),
                None,
                Path::new("/tmp/commandagent-scope-canary"),
            );
            let result = if container {
                assert_eq!(answer(&root, command), expected, "{command}");
                workspace_scope::bash_run_for_test(command, &root)
            } else {
                commandagent::tools::bash::run(command, &root, false)
            };
            drop(guard);
            stable(result).map_err(|text| text.replace(&*root.to_string_lossy(), "<root>"))
        };
        assert_eq!(run(true), run(false), "{command}");
    }
}

/// A script started by a shell stays confined by the OS; the same script as a
/// readable command does not.
#[cfg(target_os = "macos")]
#[test]
fn applied_sandbox_confines_only_the_command_that_is_not_readable() {
    use commandagent::tools::os_sandbox::{self, SandboxAvailability, SandboxMode, SandboxPolicy};

    let _turn = run_lock();
    if let SandboxAvailability::Unavailable(reason) = os_sandbox::probe() {
        eprintln!("SKIP: sandbox backend unavailable: {reason}");
        return;
    }
    let (temp, root, _guard) = linked_fixture();
    let run_tmp = temp.path().join("run-tmp");
    std::fs::create_dir_all(&run_tmp).unwrap();
    let outside = root.parent().unwrap().join("other/written.txt");
    // The script writes through a link, so only the OS sees the outside target.
    std::os::unix::fs::symlink(outside.parent().unwrap(), root.join("out")).unwrap();
    // Another process writes the executable, so no descriptor stays open here.
    let made = std::process::Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\necho x > out/written.txt\\n' > write.sh && chmod 755 write.sh",
        ])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(made.success());
    os_sandbox::install_for_test(
        SandboxMode::Auto,
        SandboxPolicy::with_home(&root, &run_tmp, root.parent().unwrap().join("home")),
        SandboxAvailability::Available,
    );
    let by_path = workspace_scope::bash_run_for_test("sh -e ./write.sh", &root);
    let confined = workspace_scope::bash_run_for_test("sh -e write.sh", &root);
    let confined_wrote = outside.exists();
    // The script calls without an option are relaxed, as the direct call is.
    for command in ["sh ./write.sh", "sh write.sh"] {
        let text = workspace_scope::bash_run_for_test(command, &root).unwrap();
        assert!(text.contains("outcome: Success"), "{command}: {text}");
        std::fs::remove_file(&outside).unwrap();
    }
    let relaxed = workspace_scope::bash_run_for_test("./write.sh", &root);
    os_sandbox::reset_for_test();
    assert!(!stable(by_path).is_ok_and(|text| text.contains("outcome: Success")));
    let confined = confined.unwrap();
    assert!(!confined.contains("outcome: Success"), "{confined}");
    assert!(confined.contains("not permitted"), "{confined}");
    assert!(!confined_wrote);
    let relaxed = relaxed.unwrap();
    assert!(relaxed.contains("outcome: Success"), "{relaxed}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "x\n");
}
