#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Print the first lines of stdin.")
    parser.add_argument("--count", required=True, type=int)
    args = parser.parse_args()
    lines = sys.stdin.read().splitlines()
    for line in lines[: args.count]:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
