use std::path::Path;
use std::time::{Duration, Instant};

use commandagent::minimal_loop::evidence::verify_runtime_acceptance;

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

const ROUND3_SCAFFOLD_CASES: &[(&str, &str)] = &[
    (
        "r3 fixed usage template",
        r##"# TODO: implement
import sys
if len(sys.argv) == 1:
    print(f"Usage: {sys.argv[0]} FILE")
else:
    pass
"##,
    ),
    (
        "r3 concat usage fixed plus done",
        r##"# TODO: implement
import sys
if len(sys.argv) == 1:
    print("usage: " + sys.argv[0])
else:
    pass
print("done")
"##,
    ),
    (
        "r3 usage to stderr",
        r##"# TODO: implement
import sys
if len(sys.argv) == 1:
    print(f"Usage: {sys.argv[0]} FILE", file=sys.stderr)
else:
    pass
"##,
    ),
    (
        "r3 unknown option stderr then ok",
        r##"# TODO
import argparse
p = argparse.ArgumentParser()
p.add_argument("--x")
a = p.parse_args()
if not a.x:
    print("unknown option", file=sys.stderr)
else:
    print("ok")
"##,
    ),
    (
        "r3 TODO in printed string",
        r##"import argparse
parser = argparse.ArgumentParser(description="hello world")
args = parser.parse_args()
print(f"TODO: process {args.path}")
"##,
    ),
    (
        "r3 TODO real work",
        r##"# TODO: real work
import argparse
parser = argparse.ArgumentParser(description="hello world")
args = parser.parse_args()
print("Processing", args.path)
print("Done")
"##,
    ),
    (
        "r3 TODO in filter function",
        r##"import argparse
def filter_lines(lines, pattern):  # TODO: implement filtering
    return lines
parser = argparse.ArgumentParser(description="hello world")
parser.add_argument("--pattern")
args = parser.parse_args()
print(filter_lines(["a"], args.pattern))
"##,
    ),
    (
        "r3 TODO docstring in process function",
        r##"import argparse
def process(text):
    """TODO: implement."""
    return text
parser = argparse.ArgumentParser(description="hello world")
args = parser.parse_args()
print(process(args.text))
"##,
    ),
    (
        "r3 TODO process return None",
        r##"import argparse
def process():
    # TODO
    return None
parser = argparse.ArgumentParser(description="hello world")
args = parser.parse_args()
process()
print("processed", args.path)
"##,
    ),
    (
        "r3 TODO list per command",
        r##"import argparse
parser = argparse.ArgumentParser(description="hello world")
parser.add_argument("cmd")
args = parser.parse_args()
if args.cmd == "list":
    print("TODO: list")
else:
    print("Unknown command:", args.path)
"##,
    ),
    (
        "r3 fixed print only",
        r##"
"""hello world"""
print("fixed")
"##,
    ),
    (
        "r3 print sys.argv[0] fixed",
        r##"
"""hello world"""
import sys
print(sys.argv[0])
"##,
    ),
    (
        "r3 print len(sys.argv) fixed",
        r##"
"""hello world"""
import sys
print(len(sys.argv))
"##,
    ),
    (
        "r3 print __doc__ fixed",
        r##"
"""hello world"""
print(__doc__)
"##,
    ),
    (
        "r3 usage expression fixed",
        r##"
"""hello world"""
import sys
usage = "usage: " + sys.argv[0]
print(usage)
"##,
    ),
    (
        "r3 stderr print excluded",
        r##"
"""hello world"""
import sys
print(sys.stdin.read(), file=sys.stderr)
"##,
    ),
    (
        "r3 stderr alias excluded",
        r##"
"""hello world"""
import sys
err = sys.stderr
err.write(sys.stdin.read())
"##,
    ),
    (
        "r3 parser description fixed",
        r##"import argparse
p = argparse.ArgumentParser(description="hello world")
print(p.description)
"##,
    ),
    (
        "r3 format help fixed",
        r##"import argparse
p = argparse.ArgumentParser(description="hello world")
print(p.format_help())
"##,
    ),
    (
        "r3 print help is not output",
        r##"import argparse
p = argparse.ArgumentParser(description="hello world")
p.print_help()
"##,
    ),
    (
        "r3 if False output unreachable",
        r##"
"""hello world"""
import sys
if False:
    print(sys.stdin.read())
"##,
    ),
    (
        "r3 output after return",
        r##"
"""hello world"""
import sys
def main():
    return
    print(sys.stdin.read())
main()
"##,
    ),
    (
        "r3 output after raise",
        r##"
"""hello world"""
import sys
def main():
    raise RuntimeError("x")
    print(sys.stdin.read())
main()
"##,
    ),
    (
        "r3 reachable NotImplementedError",
        r##"
"""hello world"""
import sys
def main():
    if len(sys.argv) < 2:
        raise NotImplementedError
    print(sys.argv[1])
main()
"##,
    ),
    (
        "r3 marker outside documentation",
        r##"
"""hello world"""
import sys
print("hello world", sys.argv[1])
"##,
    ),
    (
        "r3 marker in variable",
        r##"
"""hello world"""
import sys
msg = "hello world"
print(sys.argv[1])
"##,
    ),
    (
        "r3 marker in default value",
        r##"
"""hello world"""
import sys
def f(x="hello world"):
    print(sys.argv[1])
"##,
    ),
    (
        "r3 fake parser help marker",
        r##"
"""hello world"""
import sys
class Parser:
    def add_argument(self, *a, **kw):
        pass
p = Parser()
p.add_argument("--x", help="hello world")
print(sys.argv[1])
"##,
    ),
    (
        "r3 other marker placeholder",
        r##"
"""hello world placeholder"""
import sys
print(sys.stdin.read())
"##,
    ),
    (
        "r3 other marker coming soon",
        r##"
"""hello world"""
# coming soon
import sys
print(sys.stdin.read())
"##,
    ),
    (
        "r3 other marker press any key",
        r##"
"""hello world"""
import sys
print("press any key", sys.stdin.read())
"##,
    ),
    (
        "r3 other marker start screen",
        r##"
"""hello world"""
import sys
print("start screen", sys.stdin.read())
"##,
    ),
    (
        "r3 other marker title screen",
        r##"
"""hello world"""
import sys
print("title screen", sys.stdin.read())
"##,
    ),
    (
        "r3 other marker todo in docstring",
        r##"
"""hello world
todo: later
"""
import sys
print(sys.stdin.read())
"##,
    ),
    (
        "r4 doc strip fixed text",
        r##"
"""hello world"""
def main():
    print(__doc__.strip())
main()
"##,
    ),
    (
        "r4 greet fixed return",
        r##"
"""hello world"""
def greet():
    return "Hello, World!"
print(greet())
"##,
    ),
    (
        "r4 greet interpolation fixed",
        r##"
"""hello world"""
def greet(name="World"):
    return f"Hello, {name}!"
print(greet())
"##,
    ),
    (
        "r4 show fixed argument",
        r##"
"""hello world"""
def show(msg):
    print(msg)
show("Hello, World!")
"##,
    ),
    (
        "r4 for constant list",
        r##"
"""hello world"""
for l in ["a", "b"]:
    print(l)
"##,
    ),
    (
        "r4 upper constant",
        r##"
"""hello world"""
print("greetings".upper())
"##,
    ),
    (
        "r4 format constant",
        r##"
"""hello world"""
print("Hello, {}".format("World"))
"##,
    ),
    (
        "r4 argv0 basename only",
        r##"
"""hello world"""
import os
import sys
print(os.path.basename(sys.argv[0]))
"##,
    ),
    (
        "r5 fixed dict print with parse_args input",
        r##"
"""hello world"""
import argparse
parser = argparse.ArgumentParser()
parser.parse_args()
print({"status": "ok"})
"##,
    ),
    (
        "r5 fixed dict variable with parse_args input",
        r##"
"""hello world"""
import argparse
parser = argparse.ArgumentParser()
parser.parse_args()
R = {"status": "ok"}
print(R)
"##,
    ),
    (
        "r5 fixed set with parse_args input",
        r##"
"""hello world"""
import argparse
parser = argparse.ArgumentParser()
parser.parse_args()
print({1, 2})
"##,
    ),
    (
        "r5 fixed slice with parse_args input",
        r##"
"""hello world"""
import argparse
parser = argparse.ArgumentParser()
parser.parse_args()
print("abcdef"[0:3])
"##,
    ),
];

const ROUND3_CORRECT_CASES: &[(&str, &str)] = &[
    (
        "r3 not implemented yet dynamic output",
        r##"
"""hello world"""
import argparse
parser = argparse.ArgumentParser()
parser.add_argument("--path")
args = parser.parse_args()
print(f"Not implemented yet: {args.path}")
"##,
    ),
    (
        "r3 echo stdin lines",
        r##"
"""hello world"""
import sys
for line in sys.stdin:
    print(line)
"##,
    ),
    (
        "r3 echo file unchanged",
        r##"
"""hello world"""
import sys
data = sys.stdin.read()
open("out.txt", "w").write(data)
"##,
    ),
    (
        "r3 echo args",
        r##"
"""hello world"""
import argparse
p = argparse.ArgumentParser()
a = p.parse_args()
print(a)
"##,
    ),
    (
        "r3 echo greeting",
        r##"
"""hello world"""
name = input()
print(f"Hello, {name}!")
"##,
    ),
    (
        "r3 try except",
        r##"
"""hello world"""
import sys
try:
    data = sys.stdin.read()
except Exception:
    data = ""
print(data)
"##,
    ),
    (
        "r3 json",
        r##"
"""hello world"""
import json
import sys
data = json.load(sys.stdin)
print(json.dumps(data))
"##,
    ),
    (
        "r3 future annotations parse_args argv",
        r##"
"""hello world"""
from __future__ import annotations
import argparse
def main(argv=None):
    p = argparse.ArgumentParser()
    p.add_argument("--pattern")
    a = p.parse_args(argv)
    print(a.pattern)
if __name__ == "__main__":
    main()
"##,
    ),
    (
        "r3 list then for print",
        r##"
"""hello world"""
import sys
lines = []
for line in sys.stdin:
    lines.append(line.strip())
for line in lines:
    print(line)
"##,
    ),
    (
        "r3 count lines and words",
        r##"
"""hello world"""
import sys
text = sys.stdin.read()
print(len(text.splitlines()), len(text.split()))
"##,
    ),
    (
        "r3 dedent help example",
        r##"import argparse
import sys
import textwrap
p = argparse.ArgumentParser(
    description=textwrap.dedent(
        """
        hello world filter
        """
    )
)
p.add_argument("--pattern", required=True)
a = p.parse_args()
print(a.pattern)
"##,
    ),
    (
        "r3 add_parser help example",
        r##"
"""hello world"""
import argparse
import sys
p = argparse.ArgumentParser()
sub = p.add_subparsers()
sp = sub.add_parser("run", help="hello world")
a = p.parse_args()
print(sys.argv[1])
"##,
    ),
    (
        "r3 function docstring marker",
        r##"def process(x):
    """hello world usage"""
    return x
print(process(input()))
"##,
    ),
    (
        "r3 comment marker",
        r##"# hello world usage
import sys
print(sys.stdin.read())
"##,
    ),
    (
        "r3 multiline help marker",
        r##"import argparse
p = argparse.ArgumentParser(
    description=(
        "filter example: "
        "hello world"
    )
)
p.add_argument("--pattern", required=True, help="e.g. hello world")
a = p.parse_args()
print(a.pattern)
"##,
    ),
    (
        "r4 parse_known_args input",
        r##"
"""hello world"""
import argparse
p = argparse.ArgumentParser()
p.add_argument("--pattern")
a, rest = p.parse_known_args()
print(a.pattern)
"##,
    ),
    (
        "r4 fileinput input",
        r##"
"""hello world"""
import fileinput
for line in fileinput.input():
    print(line)
"##,
    ),
    (
        "r4 read_text input",
        r##"
"""hello world"""
from pathlib import Path
print(Path("input.txt").read_text())
"##,
    ),
];

struct Case {
    name: String,
    target: &'static str,
    source: String,
}

fn case(name: &str, source: &str, target: &'static str) -> Case {
    Case {
        name: name.to_string(),
        target,
        source: source.to_string(),
    }
}

fn fixture_case(name: &str, target: &'static str) -> Case {
    let source = std::fs::read_to_string(Path::new(FIXTURES).join(name)).unwrap();
    case(name, &source, target)
}

fn static_cases(cases: &'static [(&'static str, &'static str)], target: &'static str) -> Vec<Case> {
    cases
        .iter()
        .map(|(name, source)| case(name, source, target))
        .collect()
}

#[derive(Debug)]
struct BatchOutcome {
    passed: bool,
    weak_evidence: Vec<String>,
    roles: std::collections::BTreeMap<String, String>,
    satisfies: std::collections::BTreeMap<String, bool>,
}

fn judge_batch(cases: &[Case]) -> BatchOutcome {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for (index, item) in cases.iter().enumerate() {
        let rel = format!("case{index:04}/{}", item.target);
        let full = dir.path().join(&rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, &item.source).unwrap();
        paths.push(rel);
    }
    let report = verify_runtime_acceptance(
        dir.path(),
        &paths,
        &[],
        &[],
        &["implementation_artifact".to_string()],
        &[],
        &[],
    );
    assert_eq!(report.artifact_obligations.len(), cases.len());
    let roles = report
        .artifact_obligations
        .iter()
        .map(|item| (item.path.clone(), item.role.clone()))
        .collect();
    let satisfies = report
        .artifact_obligations
        .iter()
        .map(|item| (item.path.clone(), item.satisfies_implementation))
        .collect();
    BatchOutcome {
        passed: report.passed,
        weak_evidence: report.weak_evidence,
        roles,
        satisfies,
    }
}

fn assert_batch_roles(cases: &[Case], outcome: &BatchOutcome, role: &str, satisfies: bool) {
    for (index, item) in cases.iter().enumerate() {
        let path = format!("case{index:04}/{}", item.target);
        assert_eq!(
            outcome.roles.get(&path).map(String::as_str),
            Some(role),
            "{}: {:?}",
            item.name,
            outcome
        );
        assert_eq!(
            outcome.satisfies.get(&path).copied(),
            Some(satisfies),
            "{}: {:?}",
            item.name,
            outcome
        );
    }
}

#[test]
fn correct_programs_become_implementation() {
    let mut cases = static_cases(CORRECT_CASES, "cli.py");
    for name in [
        "working_with_docstring_usage.py",
        "working_with_help_example.py",
        "working_with_comment_usage.py",
        "working_with_multiline_help_example.py",
    ] {
        cases.push(fixture_case(name, "cli.py"));
    }
    cases.extend(static_cases(ROUND3_CORRECT_CASES, "cli.py"));
    let outcome = judge_batch(&cases);
    assert_batch_roles(&cases, &outcome, "implementation", true);
    assert!(outcome.passed, "{outcome:?}");
}

#[test]
fn real_greet_program_becomes_implementation() {
    let cases = vec![fixture_case("real_greet_main.py", "cli.py")];
    let outcome = judge_batch(&cases);
    assert_batch_roles(&cases, &outcome, "implementation", true);
    assert!(outcome.passed, "{outcome:?}");
}

#[test]
fn scaffold_programs_stay_scaffold() {
    let mut cases = static_cases(STILL_SCAFFOLD_CASES, "cli.py");
    cases.extend(static_cases(SYNTAX_ERROR_CASES, "cli.py"));
    cases.extend(static_cases(ROUND3_SCAFFOLD_CASES, "cli.py"));
    for name in [
        "fixed_print.py",
        "fixed_print_with_documentation.py",
        "scaffold_multiline_help_only.py",
        "unanalyzable_unterminated_documentation.py",
    ] {
        cases.push(fixture_case(name, "cli.py"));
    }
    cases.push(fixture_case("other_language_comment.js", "cli.js"));
    let outcome = judge_batch(&cases);
    assert_batch_roles(&cases, &outcome, "scaffold", false);
    assert!(!outcome.passed, "{outcome:?}");
    assert!(
        outcome
            .weak_evidence
            .contains(&"non_implementation_obligation_only:scaffold".to_string()),
        "{outcome:?}"
    );
}

#[test]
fn hostile_python_sources_do_not_hang_and_keep_old_judgment() {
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
    let cases = vec![
        case("deep nesting", &deep, "cli.py"),
        case("huge string", &huge, "cli.py"),
        case("NUL bytes", &nul, "cli.py"),
    ];
    let started = Instant::now();
    let outcome = judge_batch(&cases);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "hostile batch took too long"
    );
    assert_batch_roles(&cases, &outcome, "scaffold", false);
    assert!(!outcome.passed, "{outcome:?}");
}
