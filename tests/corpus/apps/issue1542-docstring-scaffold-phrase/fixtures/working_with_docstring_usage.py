#!/usr/bin/env python3
"""Filter lines that match a pattern.

Usage:
    python cli.py --pattern foo <<< "hello world"
"""

import argparse
import sys


def filter_lines(lines, pattern):
    return [line for line in lines if pattern in line]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--pattern", required=True)
    args = parser.parse_args()
    for line in filter_lines(sys.stdin, args.pattern):
        sys.stdout.write(line)


if __name__ == "__main__":
    main()
