#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Declare count and then fail.")
    parser.add_argument("--count", required=True, type=int)
    parser.parse_args()
    print("broken", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
