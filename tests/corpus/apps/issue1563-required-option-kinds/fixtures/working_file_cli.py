#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Prefix stdin lines with a file's first line.")
    parser.add_argument("--prefix-file", required=True)
    args = parser.parse_args()
    with open(args.prefix_file, encoding="utf-8") as handle:
        prefix = handle.readline().strip()
    for line in sys.stdin:
        print(f"{prefix} | {line.rstrip()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
