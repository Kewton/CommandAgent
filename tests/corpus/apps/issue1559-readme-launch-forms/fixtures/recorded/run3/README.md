# app

Python 3 CLI (stdlib only) that reports word-length statistics for words
given as arguments or read from standard input.

## Contract

- Positional words are **optional** (`nargs="*"`).
- If no positional words are given and stdin is piped (not a tty),
whitespace-separated words are read from stdin.
- `--encoding ENCODING` sets the encoding used to decode stdin
(default: `utf-8`).
- Output is always exactly three labeled lines:
- `件数:` number of words
- `合計:` total character count (sum of per-word lengths)
- `平均:` average characters per word, rounded to 2 decimals
- Exit codes: `0` on normal use (args provided or stdin piped);
`2` with a message on stderr for unrecognized options (argparse
default), e.g. `--nope`.

## Running

From the project root, either:

```sh
PYTHONPATH=src python3 -m app.main hello world!
```

or, if installed via the package (console script `app`):

```sh
pip install .
app hello world!
```

Piping words through stdin (arguments omitted):

```sh
echo "hello world!" | PYTHONPATH=src python3 -m app.main
```

## Worked example

Input words: `hello world!`

- `hello` → 5 characters
- `world!` → 6 characters

Output:

```text
件数: 2
合計: 11
平均: 5.50
```

The same three keys/labels are printed regardless of whether the words
came from arguments or stdin, and the numbers change when the input
words change.

## Exit-code behavior

```sh
PYTHONPATH=src python3 -m app.main a bb # exit 0
echo "a bb" | PYTHONPATH=src python3 -m app.main # exit 0
PYTHONPATH=src python3 -m app.main --nope # exit 2, error on stderr
```

## Usage example

Pass words as arguments; the words may also be supplied via stdin by piping them in:

```sh
PYTHONPATH=src python3 -m app.main apple kiwi cherry
# 件数: 3
# 合計: 15
# 平均: 5.00
```

The same words may also come from stdin instead of argv:

```sh
echo "apple kiwi cherry" | PYTHONPATH=src python3 -m app.main
# 件数: 3
# 合計: 15
# 平均: 5.00
```