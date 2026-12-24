#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Filter lines containing a keyword.")
    parser.add_argument("--keyword", required=True)
    args = parser.parse_args()
    for line in sys.stdin:
        if args.keyword in line:
            print(line.rstrip("\n"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
