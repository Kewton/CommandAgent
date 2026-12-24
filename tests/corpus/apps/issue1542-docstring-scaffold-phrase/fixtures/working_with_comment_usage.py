#!/usr/bin/env python3
# Usage: echo "hello world" | python cli.py --pattern hello

import sys


def filter_lines(lines, pattern):
    return [line for line in lines if pattern in line]


pattern = sys.argv[1]
for line in filter_lines(sys.stdin, pattern):
    sys.stdout.write(line)
