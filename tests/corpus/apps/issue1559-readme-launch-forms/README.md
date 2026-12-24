# issue1559-readme-launch-forms

Reduced, hand-written README shapes for Issue #1559: the `python-cli` README
step check decides whether a line starts the resolved program.

Accepted forms for `src/app/main.py` (module `app.main`):

- `python3 src/app/main.py` (the existing direct-path rule, fence optional),
- `python3 -m app.main`, in a closed fence or on a `$ ` prompt line under a
  heading of level 2 or deeper,
- the same forms after `PYTHONPATH=src` or `PYTHONPATH=./src`,
- a console script that `pyproject.toml` `[project.scripts]` maps to
  `app.main`.

Rejected: another module, another script name, a script mapped to another
module, a console script without readable `[project.scripts]`, a new form
outside a closed fence or a section, `python3 runner.py src/app/main.py`,
`python3 -c ...`, and prose that only mentions the command.

`fixtures/cases.json` lists the cases; each points at one README file under
`fixtures/readmes/` and one pyproject file under `fixtures/`.

`fixtures/recorded/run1..run3/{README.md,pyproject.toml}` are the committed
copies of the three recorded README shapes (no events or other files). The
regression test reads them from the repository and fails if any file is
missing; on the pre-#1559 parser all three fail with
`cli_readme_structure:cli_invocation_missing`.
