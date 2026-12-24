"""Filter input lines by a regular-expression pattern.

Reads lines from stdin; when stdin is empty (or absent), falls back to an
optional positional FILE argument. Prints only the lines that match
``--pattern``, preserving original order and line text.

Usage examples:
    grep-like hello <<< "hello world" | python3 src/greet/main.py --pattern hello
    printf 'a\nab\n' | python3 src/greet/main.py --pattern 'A' --ignore-case
    python3 src/greet/main.py --pattern hello data.txt   (when stdin is empty)

Only the Python 3 standard library is used. Usage errors (missing or
unrecognized options) exit with argparse's standard code 2.
"""
import argparse
import re
import sys


def build_parser():
    parser = argparse.ArgumentParser(
        prog="greet",
        description="Print lines from stdin (or FILE) matching --pattern.",
    )
    parser.add_argument(
        "--pattern",
        required=True,
        help="Regular expression (or plain substring) used to filter lines.",
    )
    parser.add_argument(
        "--ignore-case",
        action="store_true",
        help="Match case-insensitively.",
    )
    parser.add_argument(
        "file",
        nargs="?",
        default=None,
        help="Optional file to read when stdin is empty.",
    )
    return parser


def read_input(argv_namespace):
    """Return the input text: stdin if it has content, else the FILE argument."""
    text = sys.stdin.read()
    if text and argv_namespace.file is not None:
        print("warning: stdin content used; FILE argument ignored", file=sys.stderr)
    if text:
        return text
    if argv_namespace.file is not None:
        with open(argv_namespace.file, "r", encoding="utf-8") as handle:
            return handle.read()
    return ""


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)

    flags = re.IGNORECASE if args.ignore_case else 0
    matcher = re.compile(args.pattern, flags)

    text = read_input(args)
    matched = 0
    for line in text.splitlines():
        if matcher.search(line):
            print(line)
            matched += 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())