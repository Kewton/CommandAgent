#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Sort stdin lines in a chosen order.")
    parser.add_argument("--order", required=True, choices=["asc", "desc"])
    args = parser.parse_args()
    lines = [line.rstrip("\n") for line in sys.stdin]
    lines.sort(reverse=args.order == "desc")
    for line in lines:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
