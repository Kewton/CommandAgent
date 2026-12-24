# line-filter-cli

A small stdlib-only Python 3 CLI that filters input lines by a regex pattern.

## Installation

Requires Python 3.8+. No external dependencies.

```sh
pip install . # installs the `line-filter` console script
```

Or run directly from the source tree without installing:

```sh
PYTHONPATH=src python3 -m app.main [OPTIONS] [FILE]
```

## Usage

```
python3 -m app.main --pattern PATTERN [FILE]
```

| Option | Description |
| --- | --- |
| `--pattern` | (Required) Regular expression applied to each line. Only lines matching the pattern are selected. |
| `FILE` | (Optional) Input file to read. Defaults to `-`, meaning stdin. |
| `--ignore-case` | Match `--pattern` case-insensitively. |
| `-v`, `--invert` | Print lines that do NOT match `--pattern`. |
| `--count` | Print only the number of selected lines instead of the lines themselves. |

Matching lines are written to stdout with their trailing newlines preserved.
When no lines match, nothing extra is printed (no matches, no noise).

## Examples

Filter from stdin:

```sh
printf 'apple\nbanana\n' | python3 -m app.main --pattern 'ban'
# prints:
# banana
```

Filter from a file, case-insensitively:

```sh
python3 -m app.main --pattern 'BANANA' --ignore-case fruit.txt
```

Invert the match and count the result:

```sh
printf 'apple\nbanana\n' | python3 -m app.main --pattern 'ban' -v --count
# prints:
# 1
```

## Invalid options

Invalid arguments produce argparse's standard error on stderr and a non-zero
exit status:

```sh
python3 -m app.main --pattern 'ban' --nope
# stderr:
# ... error: unrecognized arguments: --nope
# (exit code 2)
```

## Exit-code contract

| Code | Meaning |
| --- | --- |
| `0` | Success (including the case of zero matching lines). |
| `2` | Argument errors (missing/unknown options, invalid regex) — via argparse or explicit handling. |

## Usage example: filtering lines with --pattern

Filter from stdin with `--pattern`, and filter a file by passing `FILE` as an argument:

```sh
printf 'INFO started\nERROR boom\nINFO retry\nWARN slow query\n' | python3 -m app.main --pattern '^INFO '
# prints:
# INFO started
# INFO retry

PYTHONPATH=src python3 -m app.main --pattern 'ban' fruit.txt
# prints (fruit.txt contains apple, banana, cherry):
# banana
```