#!/usr/bin/env python3
import argparse


def main() -> int:
    parser = argparse.ArgumentParser(description="Filter lines containing a pattern.")
    parser.add_argument("file")
    parser.add_argument("--pattern", required=True)
    args = parser.parse_args()
    with open(args.file, encoding="utf-8") as handle:
        for line in handle:
            if args.pattern in line:
                print(line.rstrip("\n"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
