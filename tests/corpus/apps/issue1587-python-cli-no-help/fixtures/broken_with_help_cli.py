#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description="Fail after accepting a file.")
    parser.add_argument("file")
    args = parser.parse_args()
    print(f"ignored {args.file}", file=sys.stderr)
    raise RuntimeError("broken with help")


if __name__ == "__main__":
    raise SystemExit(main())
