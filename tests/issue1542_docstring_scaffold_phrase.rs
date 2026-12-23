use std::path::Path;
use std::time::{Duration, Instant};

use commandagent::minimal_loop::evidence::{
    artifact_obligation_evidence, verify_runtime_acceptance,
};

const FIXTURES: &str = "tests/corpus/apps/issue1542-docstring-scaffold-phrase/fixtures";

const STILL_SCAFFOLD_CASES: &[(&str, &str)] = &[
    (
        "A1 module docstring plus print(__doc__)",
        r##"
"""hello world"""
print(__doc__)
"##,
    ),
    (
        "A2 function docstring plus print(greet.__doc__)",
        r##"def greet():
    """hello world"""


print(greet.__doc__)
"##,
    ),
    (
        "A3 ArgumentParser(description=...).print_help()",
        r##"from argparse import ArgumentParser

ArgumentParser(description="hello world").print_help()
"##,
    ),
    (
        "A4 ArgumentParser(description=...) with only parse_args()",
        r##"from argparse import ArgumentParser

parser = ArgumentParser(description="hello world")
parser.parse_args()
"##,
    ),
    (
        "A5 ArgumentParser(usage=...).print_usage()",
        r##"from argparse import ArgumentParser

ArgumentParser(usage="hello world").print_usage()
"##,
    ),
    (
        "A6 user show(help=...) prints its argument",
        r##"def show(**kwargs):
    print(kwargs["help"])


show(help="hello world")
"##,
    ),
    (
        "A7 def default description printed",
        r##"def show(description="hello world"):
    print(description)
"##,
    ),
    (
        "A8 dict(description=...)[...]",
        r##"print(dict(description="hello world")["description"])
"##,
    ),
    (
        "A9 literal format(usage=...)",
        r##"print("{usage}".format(usage="hello world"))
"##,
    ),
    (
        "B1 def main with TODO comment and pass",
        r##"def main():
    # TODO: implement
    pass
"##,
    ),
    (
        "B2 TODO comment plus raise NotImplementedError",
        r##"# TODO: implement
raise NotImplementedError
"##,
    ),
    (
        "B3 docstring TODO with pass body",
        r##"def main():
    """TODO: implement filtering."""
    pass
"##,
    ),
    (
        "B4 only docstring TODO",
        r##"
"""TODO: implement filtering."""
"##,
    ),
    ("B5 only TODO comment", "# TODO: implement\n"),
    (
        "B6 docstring marker plus fixed print",
        r##"
"""Prints hello world."""

print("greetings")
"##,
    ),
    (
        "B7 input read followed by pass with TODO marker",
        r##"# TODO: implement
import sys

data = sys.stdin.read()
pass
"##,
    ),
    (
        "B8 input read followed by raise NotImplementedError",
        r##"# TODO: implement
import sys

data = sys.stdin.read()
raise NotImplementedError(data)
"##,
    ),
    (
        "C1 docstring plus def main() without colon",
        r##"
"""hello world"""

def main()
    pass
"##,
    ),
    (
        "C2 docstring plus missing indentation",
        r##"
"""hello world"""

def main():
print("x")
"##,
    ),
    (
        "C3 docstring plus invalid characters",
        r##"
"""hello world"""

x = 1 $ ? 2
"##,
    ),
    (
        "C4 comment marker plus non-Python prose",
        r##"# hello world
This program filters lines.
"##,
    ),
    (
        "multiline argparse help only",
        r##"from argparse import ArgumentParser

parser = ArgumentParser(
    description=(
        "Usage: python cli.py <<< "
        "'hello world'"
    ),
)
parser.parse_args()
"##,
    ),
    (
        "R2-1 TODO check args raise NotImplementedError",
        r##"# TODO: implement
import sys

if len(sys.argv) < 2:
    raise NotImplementedError("missing")
"##,
    ),
    (
        "R2-2 TODO docstring check args return 0",
        r##"
"""TODO: implement."""
import sys

if len(sys.argv) < 2:
    return 0
"##,
    ),
    (
        "R2-3 TODO check args print done",
        r##"# TODO: implement
import sys

if len(sys.argv) < 2:
    print("done")
"##,
    ),
    (
        "R2-4 TODO parse_args if a.v pass",
        r##"# TODO
import argparse

p = argparse.ArgumentParser()
a = p.parse_args()
if a.v:
    pass
"##,
    ),
    (
        "R2-5 TODO parse_args if not a pass print ok",
        r##"# TODO
import argparse

p = argparse.ArgumentParser()
a = p.parse_args()
if not a:
    pass
print("ok")
"##,
    ),
    (
        "R2-6 TODO parse_args logging.debug",
        r##"# TODO
import argparse
import logging

p = argparse.ArgumentParser()
a = p.parse_args()
logging.debug(a)
"##,
    ),
    (
        "R2-7 TODO stdin read strip unused",
        r##"# TODO
import sys

sys.stdin.read().strip()
"##,
    ),
    (
        "R2-8 TODO int(input()) unused plus print ok",
        r##"# TODO
int(input())
print("ok")
"##,
    ),
    (
        "R2-9 hello world lines unused fixed print",
        r##"
"""hello world"""
import sys

lines = sys.stdin.read().splitlines()
print("greetings")
"##,
    ),
    (
        "R2-10 TODO only len(sys.argv)",
        r##"# TODO
import sys

len(sys.argv)
"##,
    ),
    (
        "R2-11 TODO write fixed text to file",
        r##"# TODO
with open("out.txt", "w") as f:
    f.write("fixed")
"##,
    ),
    (
        "R2-12 TODO open and close only",
        r##"# TODO
f = open("x")
f.close()
"##,
    ),
    (
        "R2-13 TODO uncalled function uses input",
        r##"# TODO
import sys

def unused():
    print(sys.stdin.read())

print("fixed")
"##,
    ),
    (
        "R2-14 TODO input only in if False",
        r##"# TODO
import sys

if False:
    print(sys.stdin.read())
"##,
    ),
    (
        "R2-15 TODO input only after return",
        r##"# TODO
import sys

def main():
    return
    print(sys.stdin.read())

main()
"##,
    ),
    (
        "R2-16 hello world len check print doc",
        r##"
"""hello world"""
import sys

if len(sys.argv) > 1:
    pass
print(__doc__)
"##,
    ),
    (
        "R2-17 description if a print p.description",
        r##"import argparse

p = argparse.ArgumentParser(description="hello world")
a = p.parse_args()
if a:
    print(p.description)
"##,
    ),
    (
        "R2-18 description print_help no args",
        r##"import argparse
import sys

p = argparse.ArgumentParser(description="hello world")
if len(sys.argv) == 1:
    p.print_help()
"##,
    ),
    (
        "R2-19 self-defined ArgumentParser function",
        r##"import sys

def ArgumentParser(description="hello world"):
    print(description)

if len(sys.argv) > 1:
    ArgumentParser(description="hello world")
"##,
    ),
    (
        "R2-20 self-defined ArgumentParser class",
        r##"class ArgumentParser:
    def __init__(self, description="hello world"):
        self.description = description
        print(description)

p = ArgumentParser()
"##,
    ),
    (
        "R2-21 input transformed unused",
        r##"# TODO
import sys

x = sys.argv[1].upper()
"##,
    ),
    (
        "R2-22 input after other raise",
        r##"# TODO
import sys

def main():
    raise RuntimeError("stop")
    print(sys.stdin.read())

main()
"##,
    ),
    (
        "R2-23 output on stderr is not stdout",
        r##"# TODO
import sys

a = sys.argv[1]
sys.stderr.write(a)
"##,
    ),
    (
        "R2-24 branch on input fixed print",
        r##"# TODO
import sys

if sys.argv:
    print("yes")
else:
    print("no")
"##,
    ),
    (
        "R2-25 ternary condition input fixed output",
        r##"# TODO
import sys

print("yes" if sys.argv else "no")
"##,
    ),
    (
        "R2-26 print len(sys.argv) only",
        r##"# TODO
import sys

print(len(sys.argv))
"##,
    ),
    (
        "R2-27 input then raise NotImplementedError",
        r##"# TODO
import sys

data = sys.stdin.read()
raise NotImplementedError
"##,
    ),
    (
        "R2-28 while False input output",
        r##"# TODO
import sys

while False:
    print(sys.stdin.read())
"##,
    ),
    (
        "R2-29 format_help printed",
        r##"import argparse

p = argparse.ArgumentParser(description="hello world")
print(p.format_help())
"##,
    ),
    (
        "R2-30 print file object not contents",
        r##"# TODO
f = open("x")
print(f)
"##,
    ),
    (
        "R2-31 dynamic getattr call",
        r##"# TODO
import sys

getattr(sys, "exit")(sys.argv)
"##,
    ),
    (
        "R2-32 input read and written fixed file",
        r##"# TODO
import sys

data = sys.stdin.read()
with open("out.txt", "w") as f:
    f.write("fixed")
"##,
    ),
    (
        "R2-33 input after for argv return",
        r##"# TODO
import sys

def main():
    for x in sys.argv:
        return
    print(sys.stdin.read())

if __name__ == "__main__":
    main()
"##,
    ),
    (
        "R2-34 comprehension fixed values from input",
        r##"# TODO
import sys

print([1 for x in sys.stdin if False])
"##,
    ),
    (
        "R2-35 comprehension len from input",
        r##"# TODO
import sys

print(sum(len(x) for x in sys.stdin))
"##,
    ),
    (
        "R2-36 fixed dict value selected by input",
        r##"# TODO
import sys

print({"a": "fixed"}[sys.argv[1]])
"##,
    ),
    (
        "R2-37 read after with closes file",
        r##"# TODO
with open("x") as f:
    pass
print(f.read())
"##,
    ),
    (
        "R2-38 write after close",
        r##"# TODO
import sys

f = open("out", "w")
f.close()
f.write(sys.argv[1])
"##,
    ),
    (
        "syntax error unmatched parenthesis",
        r##"
"""hello world"""
print(sys.argv[1]
"##,
    ),
    (
        "syntax error unterminated single quote",
        r##"
"""hello world"""
print("unterminated)
"##,
    ),
    (
        "syntax error bad def parameter",
        r##"
"""hello world"""
def f(1):
    pass
"##,
    ),
    (
        "syntax error missing colon in if",
        r##"
"""hello world"""
if True
    print("x")
"##,
    ),
    (
        "concatenated docstring marker only",
        r##"
(
    "hello world"
    "!"
)
"##,
    ),
    (
        "concatenated docstring marker plus fixed print",
        r##"
(
    "hello world"
    "!"
)
print("greetings")
"##,
    ),
];

const SYNTAX_ERROR_CASES: &[(&str, &str)] = &[
    (
        "syntax error unmatched bracket",
        r##"
"""hello world"""
print(sys.argv[1]
"##,
    ),
    (
        "syntax error unterminated string",
        r##"
"""hello world"""
print("unterminated)
"##,
    ),
    (
        "syntax error bad parameter",
        r##"
"""hello world"""
def f(1):
    pass
"##,
    ),
    (
        "syntax error missing if colon",
        r##"
"""hello world"""
if True
    print("x")
"##,
    ),
];

const CORRECT_CASES: &[(&str, &str)] = &[
    (
        "C1 argv upper",
        r##"
"""hello world"""
import sys

print(sys.argv[1].upper())
"##,
    ),
    (
        "C2 stdin lines",
        r##"
"""hello world"""
import sys

for line in sys.stdin:
    print(line.strip())
"##,
    ),
    (
        "C3 stdin read",
        r##"
"""hello world"""
import sys

print(sys.stdin.read())
"##,
    ),
    (
        "C4 input upper",
        r##"
"""hello world"""

data = input()
print(data.upper())
"##,
    ),
    (
        "C5 input print",
        r##"
"""hello world"""

print(input())
"##,
    ),
    (
        "C6 argparse print arg",
        r##"
"""hello world"""
import argparse

parser = argparse.ArgumentParser(description="hello world")
parser.add_argument("--pattern", required=True, help="e.g. hello world")
args = parser.parse_args()
print(args.pattern)
"##,
    ),
    (
        "C7 argparse filter lines",
        r##"
"""hello world usage"""
import argparse
import sys

parser = argparse.ArgumentParser(description="hello world")
parser.add_argument("--pattern", required=True)
args = parser.parse_args()
for line in sys.stdin:
    if args.pattern in line:
        print(line.rstrip())
"##,
    ),
    (
        "C8 file read",
        r##"
"""hello world"""
import sys

with open(sys.argv[1]) as f:
    print(f.read())
"##,
    ),
    (
        "C9 file copy",
        r##"
"""hello world"""
import sys

with open(sys.argv[1]) as src, open(sys.argv[2], "w") as dst:
    dst.write(src.read())
"##,
    ),
    (
        "C10 from sys import",
        r##"
"""hello world"""
from sys import argv, stdin

for line in stdin:
    print(line.strip())
"##,
    ),
    (
        "C11 function call",
        r##"
"""hello world"""
import sys

def clean(line):
    return line.strip().upper()

for line in sys.stdin:
    print(clean(line))
"##,
    ),
    (
        "C12 join comprehension",
        r##"
"""hello world"""
import sys

print(" ".join(x.upper() for x in sys.argv[1:]))
"##,
    ),
    (
        "C13 stdout write",
        r##"
"""hello world"""
import sys

sys.stdout.write(sys.stdin.read())
"##,
    ),
    (
        "C14 argparse main guard",
        r##"
"""hello world"""
import argparse
import sys

def main():
    parser = argparse.ArgumentParser(description="hello world")
    parser.add_argument("--pattern", required=True, help="hello world")
    args = parser.parse_args()
    for line in sys.stdin:
        if args.pattern in line:
            sys.stdout.write(line)

if __name__ == "__main__":
    main()
"##,
    ),
    (
        "C15 list append join",
        r##"
"""hello world"""
import sys

lines = []
for line in sys.stdin:
    lines.append(line.strip())
print("\n".join(lines))
"##,
    ),
    (
        "C16 while readline",
        r##"
"""hello world"""
import sys

while True:
    line = sys.stdin.readline()
    if not line:
        break
    print(line.strip())
"##,
    ),
    (
        "C17 early return arg",
        r##"
"""hello world"""
import sys

def main():
    if len(sys.argv) < 2:
        print("usage")
        return
    print(sys.argv[1])

if __name__ == "__main__":
    main()
"##,
    ),
    (
        "C18 ternary with arg",
        r##"
"""hello world"""
import sys

print(sys.argv[1].upper() if len(sys.argv) > 1 else "")
"##,
    ),
    (
        "C19 sys.argv join",
        r##"
"""hello world"""
import sys

print(" ".join(sys.argv[1:]))
"##,
    ),
    (
        "C20 file open direct",
        r##"
"""hello world"""
import sys

print(open(sys.argv[1]).read())
"##,
    ),
    (
        "C21 write file arg",
        r##"
"""hello world"""
import sys

f = open("out.txt", "w")
f.write(sys.stdin.read())
f.close()
"##,
    ),
    (
        "C22 formatted input",
        r##"
"""hello world"""
import sys

name = sys.stdin.readline().strip()
print(f"Hello, {name}!")
"##,
    ),
    (
        "C23 stdout alias",
        r##"
"""hello world"""
import sys

out = sys.stdout
out.write(sys.argv[1] + "\n")
"##,
    ),
    (
        "C24 enumerate input",
        r##"
"""hello world"""
import sys

for i, line in enumerate(sys.stdin, 1):
    print(f"{i}: {line.strip()}")
"##,
    ),
    (
        "C25 sorted input",
        r##"
"""hello world"""
import sys

print("\n".join(sorted(sys.stdin)))
"##,
    ),
    (
        "C26 comprehension input",
        r##"
"""hello world"""
import sys

print([x.strip() for x in sys.argv[1:]])
"##,
    ),
    (
        "C27 concatenated docstring with processing",
        r##"
(
    "hello world"
    "!"
)
import sys

print(sys.argv[1])
"##,
    ),
    (
        "C28 sys exit branch then processing",
        r##"
"""hello world"""
import sys

if len(sys.argv) < 2:
    print("usage")
    sys.exit(1)
print(sys.argv[1])
"##,
    ),
    (
        "C29 parser error branch then processing",
        r##"
"""hello world"""
import argparse

p = argparse.ArgumentParser()
p.add_argument("--pattern")
a = p.parse_args()
if not a.pattern:
    p.error("missing")
print(a.pattern)
"##,
    ),
    (
        "C30 function prints input before raise",
        r##"
"""hello world"""
import sys

def f():
    print(sys.argv[1])
    raise ValueError

f()
"##,
    ),
    (
        "C31 return or raise branches",
        r##"
"""hello world"""
import sys

def f(flag):
    if flag:
        return sys.argv[1]
    raise ValueError

print(f(sys.argv))
"##,
    ),
    (
        "C32 pathlib read text",
        r##"
"""hello world"""
import sys
from pathlib import Path

data = Path(sys.argv[1]).read_text()
print(data)
"##,
    ),
    (
        "C33 pathlib open read",
        r##"
"""hello world"""
from pathlib import Path

with Path("x").open() as f:
    print(f.read())
"##,
    ),
    (
        "C34 dict subscript assign input",
        r##"
"""hello world"""
import sys

d = {}
d["x"] = sys.argv[1]
print(d)
"##,
    ),
    (
        "C35 map int stdin",
        r##"
"""hello world"""
import sys

print(sum(map(int, sys.stdin)))
"##,
    ),
    (
        "C36 filter input",
        r##"
"""hello world"""
import sys

print("\n".join(filter(None, sys.stdin)))
"##,
    ),
    (
        "C37 any stdin",
        r##"
"""hello world"""
import sys

print(any(sys.stdin))
"##,
    ),
];

#[derive(Debug)]
struct Judgment {
    role: String,
    satisfies_implementation: bool,
    passed: bool,
    weak_evidence: Vec<String>,
}

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(FIXTURES).join(name)
}

fn judge_file(fixture: &str, target: &str) -> Judgment {
    let source = std::fs::read_to_string(fixture_path(fixture)).unwrap();
    judge_source(&source, target)
}

fn judge_source(source: &str, target: &str) -> Judgment {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(target), source).unwrap();
    let obligations = artifact_obligation_evidence(dir.path(), &[target.to_string()], &[]);
    let report = verify_runtime_acceptance(
        dir.path(),
        &[target.to_string()],
        &[],
        &[],
        &["implementation_artifact".to_string()],
        &[],
        &[],
    );
    Judgment {
        role: obligations[0].role.clone(),
        satisfies_implementation: obligations[0].satisfies_implementation,
        passed: report.passed,
        weak_evidence: report.weak_evidence,
    }
}

fn assert_implementation(fixture: &str) {
    let judged = judge_file(fixture, "cli.py");
    assert_eq!(judged.role, "implementation", "{fixture}: {judged:?}");
    assert!(judged.satisfies_implementation, "{fixture}: {judged:?}");
    assert!(judged.passed, "{fixture}: {judged:?}");
}

fn assert_scaffold(source: &str, name: &str) {
    let judged = judge_source(source, "cli.py");
    assert_eq!(judged.role, "scaffold", "{name}: {judged:?}");
    assert!(!judged.satisfies_implementation, "{name}: {judged:?}");
    assert!(!judged.passed, "{name}: {judged:?}");
    assert!(
        judged
            .weak_evidence
            .contains(&"non_implementation_obligation_only:scaffold".to_string()),
        "{name}: {judged:?}"
    );
}

fn python_working_program_with_hello_world_docstring_is_implementation() {
    assert_implementation("working_with_docstring_usage.py");
}

fn python_working_program_with_hello_world_help_example_is_implementation() {
    assert_implementation("working_with_help_example.py");
}

fn python_working_program_with_hello_world_comment_is_implementation() {
    assert_implementation("working_with_comment_usage.py");
}

fn python_working_program_with_multiline_help_marker_is_implementation() {
    assert_implementation("working_with_multiline_help_example.py");
}

fn python_fixed_print_program_stays_scaffold_with_and_without_documentation() {
    for fixture in ["fixed_print.py", "fixed_print_with_documentation.py"] {
        let judged = judge_file(fixture, "cli.py");
        assert_eq!(judged.role, "scaffold", "{fixture}: {judged:?}");
        assert!(!judged.satisfies_implementation, "{fixture}: {judged:?}");
        assert!(!judged.passed, "{fixture}: {judged:?}");
    }
}

fn correct_programs_with_input_processing_pass() {
    for (name, source) in CORRECT_CASES {
        let judged = judge_source(source, "cli.py");
        assert_eq!(judged.role, "implementation", "{name}: {judged:?}");
        assert!(judged.satisfies_implementation, "{name}: {judged:?}");
        assert!(judged.passed, "{name}: {judged:?}");
    }
}

fn python_scaffold_cases_without_real_processing_stay_scaffold() {
    let mut false_passes = 0;
    for (name, source) in STILL_SCAFFOLD_CASES {
        let judged = judge_source(source, "cli.py");
        if judged.passed {
            false_passes += 1;
        }
        assert_eq!(judged.role, "scaffold", "{name}: {judged:?}");
        assert!(!judged.satisfies_implementation, "{name}: {judged:?}");
        assert!(!judged.passed, "{name}: {judged:?}");
        assert!(
            judged
                .weak_evidence
                .contains(&"non_implementation_obligation_only:scaffold".to_string()),
            "{name}: {judged:?}"
        );
    }
    assert_eq!(false_passes, 0);
}

fn python_syntax_error_sources_stay_scaffold() {
    for (name, source) in SYNTAX_ERROR_CASES {
        assert_scaffold(source, name);
    }
}

fn python_unanalyzable_file_keeps_the_stricter_scaffold_result() {
    let judged = judge_file("unanalyzable_unterminated_documentation.py", "cli.py");
    assert_scaffold(
        &std::fs::read_to_string(fixture_path("unanalyzable_unterminated_documentation.py"))
            .unwrap(),
        "unterminated docstring fixture",
    );
    assert_eq!(judged.role, "scaffold", "{judged:?}");
    assert!(!judged.passed, "{judged:?}");
}

fn other_language_results_do_not_change() {
    let judged = judge_file("other_language_comment.js", "cli.js");
    assert_eq!(judged.role, "scaffold", "{judged:?}");
    assert!(!judged.satisfies_implementation, "{judged:?}");
    assert!(!judged.passed, "{judged:?}");
}

#[test]
fn issue1542_python_scaffold_policy() {
    python_working_program_with_hello_world_docstring_is_implementation();
    python_working_program_with_hello_world_help_example_is_implementation();
    python_working_program_with_hello_world_comment_is_implementation();
    python_working_program_with_multiline_help_marker_is_implementation();
    python_fixed_print_program_stays_scaffold_with_and_without_documentation();
    correct_programs_with_input_processing_pass();
    python_scaffold_cases_without_real_processing_stay_scaffold();
    python_syntax_error_sources_stay_scaffold();
    python_unanalyzable_file_keeps_the_stricter_scaffold_result();
    other_language_results_do_not_change();
    hostile_python_sources_do_not_hang_and_keep_the_old_judgment();
}

fn hostile_python_sources_do_not_hang_and_keep_the_old_judgment() {
    let deep = format!(
        "\"\"\"hello world\"\"\"\nx = {}1{}\n",
        "(".repeat(5_000),
        ")".repeat(5_000)
    );
    let huge = format!(
        "\"\"\"{} hello world\"\"\"\nprint(\"x\")\n",
        "a".repeat(300 * 1024)
    );
    let nul = "\"\"\"hello world\"\"\"\nprint(\"x\")\0\n".to_string();
    for (name, source) in [
        ("deep nesting", deep),
        ("huge string", huge),
        ("NUL bytes", nul),
    ] {
        let started = Instant::now();
        let judged = judge_source(&source, "cli.py");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{name} took too long"
        );
        assert_eq!(judged.role, "scaffold", "{name}: {judged:?}");
        assert!(!judged.passed, "{name}: {judged:?}");
    }
}
