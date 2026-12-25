#!/usr/bin/env python3
import argparse


def main() -> int:
    parser = argparse.ArgumentParser(description="Count lines, words and characters.")
    parser.add_argument("file")
    args = parser.parse_args()
    with open(args.file, encoding="utf-8") as handle:
        data = handle.read()
    print(f"{len(data.splitlines())} {len(data.split())} {len(data)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
