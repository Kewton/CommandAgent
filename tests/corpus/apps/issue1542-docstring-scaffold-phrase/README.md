# Python docstring scaffold phrase (#1542)

A working Python program was judged a scaffold because a usage example in its
docstring contained "hello world". The fix targets only that phrase and only
when every occurrence is inside documentation, reachable code reads one of the
supported input sources, and reachable code has an output whose value is not
fixed.

## What the fixtures pin

- `fixtures/real_greet_main.py`: the real regex line filter whose docstring
  contains a "hello world" usage example. It is a scaffold under the old rule
  and an implementation under the new rule.
- `fixtures/working_with_docstring_usage.py`: a working line filter whose
  module docstring shows `<<< "hello world"`. It is judged an implementation.
- `fixtures/working_with_help_example.py`: a working line filter whose
  docstring is clean and whose argparse `description`, `epilog` and `help` texts
  show the same example. It is judged an implementation.
- `fixtures/working_with_comment_usage.py`: a working line filter with the
  example only in a comment. It is judged an implementation.
- `fixtures/working_with_multiline_help_example.py`: the argparse help texts are
  split over several lines. It is judged an implementation.
- `fixtures/fixed_print.py`: only `print("hello world")`, no documentation. It
  stays a scaffold.
- `fixtures/fixed_print_with_documentation.py`: a docstring and comment plus
  `print("hello world")`. It stays a scaffold.
- `fixtures/scaffold_multiline_help_only.py`: a multiline argparse description
  and `parse_args()` with no non-fixed output. It stays a scaffold.
- `fixtures/unanalyzable_unterminated_documentation.py`: an unterminated
  docstring, so the file cannot be analyzed reliably. It keeps the stricter
  scaffold result.
- `fixtures/other_language_comment.js`: a JavaScript comment with the phrase and
  working code. It stays a scaffold, unchanged from the base.
- `fixtures/fake_python3.sh`: a fake `python3` that would write a sentinel and
  print `PASS`. A unit test puts it in `<workspace>/node_modules/.bin/python3`
  and asserts it is never chosen or run.

`tests/issue1542_docstring_scaffold_phrase.rs` writes cases into temporary
workspaces and checks the roles and acceptance report from the public evidence
API. Sources are batched into one python3 process per workspace. The Python
check uses `python3 -I -S -B`, `ast.parse` on standard input only, and keeps the
old judgment for any syntax error, timeout, missing python3 or oversized input.

## Provenance

Hand-authored except `fixtures/real_greet_main.py`, copied from the Issue's
recorded input example. No external smoke task, grader input, expected value,
model output, generated code, host path or credential is stored or copied here.
The corpus regression case only checks the working docstring fixture passes the
implementation obligation.
