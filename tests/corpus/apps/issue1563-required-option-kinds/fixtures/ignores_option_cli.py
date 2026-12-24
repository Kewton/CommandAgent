#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Declare count and ignore it.")
    parser.add_argument("--count", required=True, type=int)
    parser.parse_args()
    for line in sys.stdin:
        print(line.rstrip("\n"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
