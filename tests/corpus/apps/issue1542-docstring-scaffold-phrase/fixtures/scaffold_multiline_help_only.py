#!/usr/bin/env python3
from argparse import ArgumentParser

parser = ArgumentParser(
    description=(
        "Usage: python cli.py <<< "
        "'hello world'"
    ),
)
parser.parse_args()
