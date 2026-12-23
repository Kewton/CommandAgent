#!/usr/bin/env python3
"""Filter lines that match a pattern."""

from argparse import ArgumentParser
import sys


def filter_lines(lines, pattern):
    return [line for line in lines if pattern in line]


def main():
    parser = ArgumentParser(
        description=(
            "Filter lines. Example: "
            "echo 'hello world' | python cli.py --pattern hello"
        ),
        epilog=(
            "Usage: python cli.py --pattern hello "
            "<<< 'hello world'"
        ),
    )
    parser.add_argument(
        "--pattern",
        required=True,
        help="substring to match; e.g. hello world",
    )
    args = parser.parse_args()
    for line in filter_lines(sys.stdin, args.pattern):
        sys.stdout.write(line)


if __name__ == "__main__":
    main()
