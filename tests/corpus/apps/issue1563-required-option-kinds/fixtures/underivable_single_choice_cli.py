#!/usr/bin/env python3
import argparse


def main() -> int:
    parser = argparse.ArgumentParser(description="Declare a single choice.")
    parser.add_argument("--mode", required=True, choices=["only"])
    parser.parse_args()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
