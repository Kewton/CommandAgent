#!/usr/bin/env python3
import sys


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: app <filename>", file=sys.stderr)
        return 2
    try:
        with open(sys.argv[1], encoding="utf-8") as handle:
            data = handle.read()
    except OSError as error:
        print(error, file=sys.stderr)
        return 1
    lines = len(data.splitlines())
    words = len(data.split())
    chars = len(data)
    print(f"{lines} {words} {chars}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
