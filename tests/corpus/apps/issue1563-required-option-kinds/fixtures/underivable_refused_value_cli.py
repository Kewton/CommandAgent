#!/usr/bin/env python3
import argparse


def reject(value: str) -> str:
    raise argparse.ArgumentTypeError(f"no value accepted: {value}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Refuse every declared value.")
    parser.add_argument("--kind", required=True, type=reject)
    parser.parse_args()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
