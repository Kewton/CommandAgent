# Python docstring scaffold phrase (#1542)

A working Python program was judged a scaffold because a usage example in its
docstring contained "hello world". The scaffold phrase check lowercased the
whole file, documentation included.

## What the fixtures pin

- `fixtures/working_with_docstring_usage.py`: a working line filter whose
  module docstring shows `<<< "hello world"`. It is judged an implementation.
- `fixtures/working_with_help_example.py`: a working line filter whose docstring
  is clean and whose argparse `description`, `epilog` and `help` texts show the
  same example. It is judged an implementation.
- `fixtures/fixed_print.py`: only `print("hello world")`, no documentation. It
  stays a scaffold.
- `fixtures/fixed_print_with_documentation.py`: a docstring and comment plus
  `print("hello world")`. It stays a scaffold.
- `fixtures/unanalyzable_unterminated_documentation.py`: an unterminated
  docstring, so the file cannot be analyzed reliably. It keeps the stricter
  scaffold result.
- `fixtures/other_language_comment.js`: a JavaScript comment with the phrase and
  working code. It stays a scaffold, unchanged from the base.

`tests/issue1542_docstring_scaffold_phrase.rs` writes each source into a
temporary directory and asserts the role and acceptance report produced by the
public evidence API.

## Provenance

Hand-authored. No external smoke task, grader input, expected value, model
output, generated code, host path or credential is stored or copied here. The
corpus regression case only checks the working docstring fixture passes the
implementation obligation.
