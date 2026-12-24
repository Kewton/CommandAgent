# app

A stdlib-only CLI that filters input lines by `--pattern`, printing only the
matching lines to stdout in their original order.

## Usage

```
app --pattern <PATTERN> [FILE]
python3 -m app.main --pattern <PATTERN> [FILE]
```

- `--pattern PATTERN` (required): select lines containing `PATTERN`.
Matched as a plain substring by default.
- `--regex`: treat `--pattern` as a regular expression instead of a substring.
- `FILE` (optional): read lines from this file. When omitted, lines are read
from stdin. Matching lines are always written to stdout, each with a
trailing newline, order preserved.

## Exit codes

| Code | Meaning |
|------|------------------------------------------------|
| 0 | Normal completion |
| 2 | Unrecognized option or missing required option |
| 1 | Input FILE does not exist / cannot be read |

## Examples

Run the CLI with `--pattern` to filter lines by substring (prints `banana` only):

```console
$ printf 'apple\nbanana\ncherry\n' | app --pattern banana
banana
```

The same input with a different pattern prints a different line:

```console
$ printf 'apple\nbanana\ncherry\n' | app --pattern apple
apple
```

Filter a file instead of stdin:

```console
$ printf 'foo 1\nbar 2\nfoo 3\n' > data.txt
$ app --pattern foo data.txt
foo 1
foo 3
```

Use `--regex` for pattern matching:

```console
$ printf 'cat\nfat\nhat\ndog\n' | app --regex 'ha.t'
hat
```

An unrecognized option exits non-zero (exit code 2):

```console
$ printf 'apple\n' | app --bogus
usage: app [-h] --pattern PATTERN [--regex] [file]
app: error: unrecognized arguments: --bogus
$ echo $?
2
```

A missing input file exits with code 1 and a stderr message:

```console
$ app --pattern x missing.txt
error: cannot read missing.txt: [Errno 2] No such file or directory: 'missing.txt'
$ echo $?
1
```