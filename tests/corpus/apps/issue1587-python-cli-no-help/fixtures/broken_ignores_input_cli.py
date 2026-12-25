#!/usr/bin/env python3
import sys


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: app <filename>", file=sys.stderr)
        return 2
    print("fixed output")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
