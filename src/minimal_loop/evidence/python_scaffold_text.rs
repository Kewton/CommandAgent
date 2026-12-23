use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::bounded_process::{self, BoundedProcessOptions, BoundedProcessOutcomeKind};
use crate::minimal_loop::verifier_env;

const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(2);

const PYTHON_ANALYZER_SCRIPT: &str = r#"
import ast
import io
import sys
import tokenize

ASCII_LOWER = str.maketrans(
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz"
)
PARSE_METHODS = {"parse_args", "parse_known_args", "parse_intermixed_args"}
PARSER_RETURNING_METHODS = {
    "add_argument_group",
    "add_mutually_exclusive_group",
    "add_subparsers",
    "add_parser",
}
PARSER_DOC_KEYS = {"help", "description", "epilog", "usage"}
CTOR_DOC_KEYS = {"description", "epilog", "usage"}
READ_METHODS = {"read", "readline", "readlines", "read_text", "read_bytes"}


def emit(value):
    sys.stdout.write(value)
    sys.stdout.flush()


def param_names(func):
    a = func.args
    names = [x.arg for x in list(a.posonlyargs) + list(a.args) + list(a.kwonlyargs)]
    if a.vararg is not None:
        names.append(a.vararg.arg)
    if a.kwarg is not None:
        names.append(a.kwarg.arg)
    return names


def positional_param_names(func):
    a = func.args
    return [x.arg for x in list(a.posonlyargs) + list(a.args)]


def is_ctor_call(node, module_aliases, ctor_names):
    if not isinstance(node, ast.Call):
        return False
    f = node.func
    if isinstance(f, ast.Name):
        return f.id in ctor_names
    if isinstance(f, ast.Attribute) and f.attr == "ArgumentParser":
        return isinstance(f.value, ast.Name) and f.value.id in module_aliases
    return False


def is_parser_value(node, parser_vars, module_aliases, ctor_names):
    if node is None:
        return False
    if is_ctor_call(node, module_aliases, ctor_names):
        return True
    if isinstance(node, ast.Name) and node.id in parser_vars:
        return True
    if isinstance(node, ast.Call):
        f = node.func
        if isinstance(f, ast.Attribute) and f.attr in PARSER_RETURNING_METHODS:
            return is_parser_value(
                f.value, parser_vars, module_aliases, ctor_names
            )
    return False


def collect_argparse_names(tree):
    module_aliases = {"argparse"}
    ctor_names = {"ArgumentParser"}
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name == "argparse":
                    module_aliases.add(alias.asname or "argparse")
        elif isinstance(node, ast.ImportFrom) and node.module == "argparse":
            for alias in node.names:
                if alias.name == "ArgumentParser":
                    ctor_names.add(alias.asname or "ArgumentParser")
    return module_aliases, ctor_names


def collect_parser_vars(tree, module_aliases, ctor_names):
    parser_vars = set()
    changed = True
    while changed:
        changed = False
        for node in ast.walk(tree):
            pairs = []
            if isinstance(node, ast.Assign):
                for target in node.targets:
                    pairs.append((target, node.value))
            elif isinstance(node, ast.AnnAssign):
                pairs.append((node.target, node.value))
            for target, value in pairs:
                if isinstance(target, ast.Name) and is_parser_value(
                    value, parser_vars, module_aliases, ctor_names
                ):
                    if target.id not in parser_vars:
                        parser_vars.add(target.id)
                        changed = True
    return parser_vars


def line_char_starts(text):
    starts = [0]
    for i, ch in enumerate(text):
        if ch == "\n":
            starts.append(i + 1)
    return starts


def byte_col_to_char_col(line, col_bytes):
    raw = line.encode("utf-8")
    if col_bytes > len(raw):
        col_bytes = len(raw)
    return len(raw[:col_bytes].decode("utf-8", "replace"))


def node_char_range(node, lines, starts):
    lineno = getattr(node, "lineno", None)
    end_lineno = getattr(node, "end_lineno", None)
    if lineno is None or end_lineno is None:
        return None
    if lineno < 1 or end_lineno < 1 or lineno > len(lines) or end_lineno > len(lines):
        return None
    start = starts[lineno - 1] + byte_col_to_char_col(
        lines[lineno - 1], node.col_offset
    )
    end = starts[end_lineno - 1] + byte_col_to_char_col(
        lines[end_lineno - 1], node.end_col_offset
    )
    if end < start:
        return None
    return (start, end)


def collect_docstring_ranges(tree, lines, starts):
    ranges = []
    for node in ast.walk(tree):
        if isinstance(
            node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)
        ):
            body = getattr(node, "body", None)
            if body and isinstance(body[0], ast.Expr):
                val = body[0].value
                if isinstance(val, ast.Constant) and isinstance(val.value, str):
                    r = node_char_range(val, lines, starts)
                    if r is not None:
                        ranges.append(r)
    return ranges


def collect_comment_ranges(text, starts):
    ranges = []
    try:
        for tok in tokenize.generate_tokens(io.StringIO(text).readline):
            if tok.type == tokenize.COMMENT:
                (sr, sc), (er, ec) = tok.start, tok.end
                if sr < 1 or er < 1 or sr > len(starts) or er > len(starts):
                    continue
                start = starts[sr - 1] + sc
                end = starts[er - 1] + ec
                ranges.append((start, end))
    except BaseException:
        return None
    return ranges


def collect_argparse_doc_ranges(
    tree, lines, starts, module_aliases, ctor_names, parser_vars
):
    ranges = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        if is_ctor_call(node, module_aliases, ctor_names):
            keys = CTOR_DOC_KEYS
        elif (
            isinstance(node.func, ast.Attribute)
            and is_parser_value(
                node.func.value, parser_vars, module_aliases, ctor_names
            )
        ):
            keys = PARSER_DOC_KEYS
        else:
            continue
        for kw in node.keywords:
            if kw.arg in keys:
                r = node_char_range(kw.value, lines, starts)
                if r is not None:
                    ranges.append(r)
    return ranges


def remove_ranges(text, ranges):
    chars = list(text)
    n = len(chars)
    for start, end in ranges:
        if start < 0:
            start = 0
        if end > n:
            end = n
        if end <= start:
            continue
        for i in range(start, end):
            if chars[i] != "\n":
                chars[i] = " "
    return "".join(chars)


def is_not_implemented_error(node):
    if isinstance(node, ast.Call):
        node = node.func
    if isinstance(node, ast.Name):
        return node.id == "NotImplementedError"
    if isinstance(node, ast.Attribute):
        return node.attr == "NotImplementedError"
    return False


def is_path_call(node):
    if not isinstance(node, ast.Call):
        return False
    f = node.func
    if isinstance(f, ast.Name) and f.id in ("Path", "PurePath"):
        return True
    if isinstance(f, ast.Attribute) and f.attr in ("Path", "PurePath"):
        return isinstance(f.value, ast.Name)
    return False


class Analyzer:
    def __init__(self, tree, parser_vars, ctor_names, module_aliases):
        self.tree = tree
        self.parser_vars = parser_vars
        self.ctor_names = ctor_names
        self.module_aliases = module_aliases
        self.processed = False
        self.functions = {}
        self.param_taints = {}
        self.return_taints = {}
        self.module_scope = {}
        self.collect_functions()

    def collect_functions(self):
        for node in ast.walk(self.tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                self.functions.setdefault(node.name, []).append(node)
                self.param_taints.setdefault(node.name, {})
                for p in param_names(node):
                    self.param_taints[node.name].setdefault(p, False)
                self.return_taints.setdefault(node.name, False)

    def lookup(self, name, scope):
        if name in scope:
            return scope[name]
        return self.module_scope.get(name, False)

    def assign_target(self, target, tainted, scope, cur):
        if isinstance(target, ast.Name):
            if tainted:
                scope[target.id] = True
            else:
                scope.setdefault(target.id, False)
        elif isinstance(target, (ast.Tuple, ast.List)):
            for elt in target.elts:
                self.assign_target(elt, tainted, scope, cur)
        elif isinstance(target, ast.Starred):
            self.assign_target(target.value, tainted, scope, cur)
        elif isinstance(target, ast.Attribute):
            base = self.eval_expr(target.value, scope, cur)
            if tainted or base:
                self.processed = True
        elif isinstance(target, ast.Subscript):
            base = self.eval_expr(target.value, scope, cur)
            idx = self.eval_expr(target.slice, scope, cur)
            if tainted or base or idx:
                self.processed = True
        else:
            if tainted:
                self.processed = True

    def is_parser_receiver(self, node):
        if isinstance(node, ast.Name) and node.id in self.parser_vars:
            return True
        if isinstance(node, ast.Call):
            f = node.func
            if isinstance(f, ast.Attribute) and f.attr in PARSER_RETURNING_METHODS:
                return self.is_parser_receiver(f.value)
            if isinstance(f, ast.Name) and f.id in self.ctor_names:
                return True
            if (
                isinstance(f, ast.Attribute)
                and f.attr == "ArgumentParser"
                and isinstance(f.value, ast.Name)
                and f.value.id in self.module_aliases
            ):
                return True
        return False

    def taint_local_params(self, name, node, arg_taints, kw_taints):
        funcs = self.functions.get(name)
        if not funcs:
            return
        func = funcs[0]
        pos = positional_param_names(func)
        vararg = func.args.vararg.arg if func.args.vararg is not None else None
        kwarg = func.args.kwarg.arg if func.args.kwarg is not None else None
        ptaints = self.param_taints.setdefault(name, {})
        for p in param_names(func):
            ptaints.setdefault(p, False)
        for idx, tainted in enumerate(arg_taints):
            if not tainted:
                continue
            if idx < len(pos):
                ptaints[pos[idx]] = True
            elif vararg is not None:
                ptaints[vararg] = True
        for kw, tainted in zip(node.keywords, kw_taints):
            if not tainted:
                continue
            if kw.arg is None:
                for p in ptaints:
                    ptaints[p] = True
            elif kw.arg in ptaints:
                ptaints[kw.arg] = True
            elif kwarg is not None:
                ptaints[kwarg] = True

    def eval_call(self, node, scope, cur):
        fnode = node.func
        if isinstance(fnode, ast.Attribute) and fnode.attr in PARSE_METHODS:
            if self.is_parser_receiver(fnode.value):
                for arg in node.args:
                    self.eval_expr(arg, scope, cur)
                for kw in node.keywords:
                    self.eval_expr(kw.value, scope, cur)
                return True
        receiver_tainted = False
        if isinstance(fnode, ast.Attribute):
            receiver_tainted = self.eval_expr(fnode.value, scope, cur)
        arg_taints = [self.eval_expr(a, scope, cur) for a in node.args]
        kw_taints = [self.eval_expr(kw.value, scope, cur) for kw in node.keywords]
        any_arg = any(arg_taints) or any(kw_taints)
        if isinstance(fnode, ast.Name):
            if fnode.id in ("input", "open"):
                return True
            if fnode.id in self.functions:
                self.taint_local_params(
                    fnode.id, node, arg_taints, kw_taints
                )
                return self.return_taints.get(fnode.id, False)
            if any_arg:
                self.processed = True
                return True
            return False
        if isinstance(fnode, ast.Attribute):
            if fnode.attr in READ_METHODS and (
                receiver_tainted or is_path_call(fnode.value)
            ):
                return True
            if receiver_tainted or any_arg:
                self.processed = True
                return True
            return False
        fn_taint = self.eval_expr(fnode, scope, cur)
        if fn_taint or any_arg:
            self.processed = True
            return True
        return False

    def eval_comprehension(self, node, scope, cur):
        local = dict(scope)
        tainted = False
        produced = False
        for gen in node.generators:
            it = self.eval_expr(gen.iter, local, cur)
            if it:
                produced = True
                self.assign_target(gen.target, True, local, cur)
            else:
                self.assign_target(gen.target, False, local, cur)
            for cond in gen.ifs:
                c = self.eval_expr(cond, local, cur)
                if c:
                    self.processed = True
                    tainted = True
        if isinstance(node, ast.DictComp):
            k = self.eval_expr(node.key, local, cur)
            v = self.eval_expr(node.value, local, cur)
            elem = k or v
        else:
            elem = self.eval_expr(node.elt, local, cur)
        if produced:
            self.processed = True
            tainted = True
        return tainted or elem

    def eval_expr(self, node, scope, cur):
        if node is None:
            return False
        if isinstance(node, ast.Constant):
            return False
        if isinstance(node, ast.Name):
            return self.lookup(node.id, scope)
        if isinstance(node, ast.Attribute):
            base = self.eval_expr(node.value, scope, cur)
            if (
                isinstance(node.value, ast.Name)
                and node.value.id == "sys"
                and node.attr in ("argv", "stdin")
            ):
                return True
            if node.attr == "__doc__":
                return False
            return base
        if isinstance(node, ast.Subscript):
            val = self.eval_expr(node.value, scope, cur)
            idx = self.eval_expr(node.slice, scope, cur)
            if idx:
                self.processed = True
            return val or idx
        if isinstance(node, ast.Slice):
            parts = [
                self.eval_expr(node.lower, scope, cur),
                self.eval_expr(node.upper, scope, cur),
                self.eval_expr(node.step, scope, cur),
            ]
            return any(parts)
        if isinstance(node, ast.Starred):
            return self.eval_expr(node.value, scope, cur)
        if isinstance(node, ast.BinOp):
            t = self.eval_expr(node.left, scope, cur) or self.eval_expr(
                node.right, scope, cur
            )
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.BoolOp):
            vals = [self.eval_expr(v, scope, cur) for v in node.values]
            t = any(vals)
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.UnaryOp):
            t = self.eval_expr(node.operand, scope, cur)
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.Compare):
            vals = [self.eval_expr(node.left, scope, cur)] + [
                self.eval_expr(v, scope, cur) for v in node.comparators
            ]
            t = any(vals)
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.IfExp):
            test = self.eval_expr(node.test, scope, cur)
            body = self.eval_expr(node.body, scope, cur)
            orelse = self.eval_expr(node.orelse, scope, cur)
            t = test or body or orelse
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.Call):
            return self.eval_call(node, scope, cur)
        if isinstance(node, (ast.ListComp, ast.SetComp, ast.GeneratorExp, ast.DictComp)):
            return self.eval_comprehension(node, scope, cur)
        if isinstance(node, ast.Dict):
            vals = []
            for k in node.keys:
                if k is not None:
                    vals.append(self.eval_expr(k, scope, cur))
            for v in node.values:
                vals.append(self.eval_expr(v, scope, cur))
            return any(vals)
        if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
            return any(
                self.eval_expr(e, scope, cur) for e in node.elts
            )
        if isinstance(node, ast.JoinedStr):
            t = any(
                self.eval_expr(v, scope, cur) for v in node.values
            )
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.FormattedValue):
            t = self.eval_expr(node.value, scope, cur)
            if node.format_spec is not None:
                t = self.eval_expr(node.format_spec, scope, cur) or t
            if t:
                self.processed = True
            return t
        if isinstance(node, ast.NamedExpr):
            t = self.eval_expr(node.value, scope, cur)
            self.assign_target(node.target, t, scope, cur)
            return t
        if isinstance(node, ast.Await):
            return self.eval_expr(node.value, scope, cur)
        if isinstance(node, (ast.Yield, ast.YieldFrom)):
            return self.eval_expr(node.value, scope, cur)
        if isinstance(node, ast.Lambda):
            local = dict(scope)
            for p in param_names(node):
                local[p] = False
            return self.eval_expr(node.body, local, cur)
        t = False
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.expr):
                t = self.eval_expr(child, scope, cur) or t
        return t

    def analyze_block(self, stmts, scope, cur):
        for stmt in stmts:
            self.analyze_stmt(stmt, scope, cur)

    def analyze_stmt(self, stmt, scope, cur):
        if isinstance(stmt, ast.Expr):
            self.eval_expr(stmt.value, scope, cur)
        elif isinstance(stmt, ast.Assign):
            t = self.eval_expr(stmt.value, scope, cur)
            for target in stmt.targets:
                self.assign_target(target, t, scope, cur)
        elif isinstance(stmt, ast.AnnAssign):
            t = self.eval_expr(stmt.value, scope, cur)
            self.assign_target(stmt.target, t, scope, cur)
        elif isinstance(stmt, ast.AugAssign):
            cur_t = self.eval_expr(stmt.target, scope, cur)
            val_t = self.eval_expr(stmt.value, scope, cur)
            t = cur_t or val_t
            if t:
                self.processed = True
            self.assign_target(stmt.target, t, scope, cur)
        elif isinstance(stmt, ast.Return):
            t = self.eval_expr(stmt.value, scope, cur)
            if t:
                cur["return_tainted"] = True
        elif isinstance(stmt, ast.If):
            t = self.eval_expr(stmt.test, scope, cur)
            if t:
                self.processed = True
            self.analyze_block(stmt.body, scope, cur)
            self.analyze_block(stmt.orelse, scope, cur)
        elif isinstance(stmt, ast.For) or (
            hasattr(ast, "AsyncFor") and isinstance(stmt, ast.AsyncFor)
        ):
            it = self.eval_expr(stmt.iter, scope, cur)
            self.assign_target(stmt.target, it, scope, cur)
            self.analyze_block(stmt.body, scope, cur)
            self.analyze_block(stmt.orelse, scope, cur)
        elif isinstance(stmt, ast.While):
            t = self.eval_expr(stmt.test, scope, cur)
            if t:
                self.processed = True
            self.analyze_block(stmt.body, scope, cur)
            self.analyze_block(stmt.orelse, scope, cur)
        elif isinstance(stmt, ast.With) or (
            hasattr(ast, "AsyncWith") and isinstance(stmt, ast.AsyncWith)
        ):
            for item in stmt.items:
                t = self.eval_expr(item.context_expr, scope, cur)
                if item.optional_vars is not None:
                    self.assign_target(item.optional_vars, t, scope, cur)
            self.analyze_block(stmt.body, scope, cur)
        elif type(stmt).__name__ in ("Try", "TryStar"):
            self.analyze_block(stmt.body, scope, cur)
            for handler in getattr(stmt, "handlers", []):
                if handler.type is not None:
                    self.eval_expr(handler.type, scope, cur)
                if handler.name:
                    scope.setdefault(handler.name, False)
                self.analyze_block(handler.body, scope, cur)
            self.analyze_block(getattr(stmt, "orelse", []), scope, cur)
            self.analyze_block(getattr(stmt, "finalbody", []), scope, cur)
        elif isinstance(stmt, ast.Raise):
            if not is_not_implemented_error(stmt.exc):
                self.eval_expr(stmt.exc, scope, cur)
            self.eval_expr(stmt.cause, scope, cur)
        elif isinstance(stmt, ast.Assert):
            t = self.eval_expr(stmt.test, scope, cur)
            if t:
                self.processed = True
            self.eval_expr(stmt.msg, scope, cur)
        elif isinstance(stmt, ast.Delete):
            for target in stmt.targets:
                self.eval_expr(target, scope, cur)
        elif isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for dec in stmt.decorator_list:
                self.eval_expr(dec, scope, cur)
            for default in list(stmt.args.defaults) + list(
                stmt.args.kw_defaults
            ):
                self.eval_expr(default, scope, cur)
        elif isinstance(stmt, ast.ClassDef):
            for dec in stmt.decorator_list:
                self.eval_expr(dec, scope, cur)
            for base in stmt.bases:
                self.eval_expr(base, scope, cur)
            for kw in stmt.keywords:
                self.eval_expr(kw.value, scope, cur)
            self.analyze_block(stmt.body, scope, cur)
        elif hasattr(ast, "Match") and isinstance(stmt, ast.Match):
            t = self.eval_expr(stmt.subject, scope, cur)
            if t:
                self.processed = True
            for case in stmt.cases:
                if getattr(case, "guard", None) is not None:
                    g = self.eval_expr(case.guard, scope, cur)
                    if g:
                        self.processed = True
                self.analyze_block(case.body, scope, cur)

    def analyze_function(self, name, func):
        scope = {}
        ptaints = self.param_taints.get(name, {})
        for p in param_names(func):
            scope[p] = ptaints.get(p, False)
        cur = {"return_tainted": False}
        self.analyze_block(func.body, scope, cur)
        if cur["return_tainted"]:
            self.return_taints[name] = True

    def pass_once(self):
        old_params = {
            name: dict(taints) for name, taints in self.param_taints.items()
        }
        old_returns = dict(self.return_taints)
        self.module_scope = {}
        cur = {"return_tainted": False}
        self.analyze_block(self.tree.body, self.module_scope, cur)
        for name, funcs in list(self.functions.items()):
            for func in funcs:
                self.analyze_function(name, func)
        return old_params != self.param_taints or old_returns != self.return_taints

    def run(self):
        for _ in range(16):
            if not self.pass_once():
                break
        return self.processed


def main():
    markers = [m.translate(ASCII_LOWER) for m in sys.argv[1:] if m]
    if not markers:
        emit("KEEP\n")
        return
    data = sys.stdin.buffer.read()
    try:
        text = data.decode("utf-8")
    except BaseException:
        emit("KEEP\n")
        return
    if text.startswith("\ufeff"):
        text = text[1:]
    if "\x00" in text:
        emit("KEEP\n")
        return
    try:
        tree = ast.parse(text)
    except BaseException:
        emit("KEEP\n")
        return
    try:
        lines = text.splitlines(keepends=True)
        starts = line_char_starts(text)
        module_aliases, ctor_names = collect_argparse_names(tree)
        parser_vars = collect_parser_vars(tree, module_aliases, ctor_names)
        ranges = []
        ranges.extend(collect_docstring_ranges(tree, lines, starts))
        ranges.extend(collect_argparse_doc_ranges(
            tree, lines, starts, module_aliases, ctor_names, parser_vars
        ))
        comment_ranges = collect_comment_ranges(text, starts)
        if comment_ranges is None:
            emit("KEEP\n")
            return
        ranges.extend(comment_ranges)
        remaining = remove_ranges(text, ranges)
        lowered = remaining.translate(ASCII_LOWER)
        for marker in markers:
            if marker and marker in lowered:
                emit("KEEP\n")
                return
        analyzer = Analyzer(tree, parser_vars, ctor_names, module_aliases)
        if analyzer.run():
            emit("PASS\n")
        else:
            emit("KEEP\n")
    except BaseException:
        emit("KEEP\n")


main()
"#;

pub(super) fn confirmed_documentation_only_marker(
    source: &str,
    root: &Path,
    markers: &[&str],
) -> bool {
    if markers.is_empty() || source.len() > MAX_SOURCE_BYTES || source.as_bytes().contains(&0) {
        return false;
    }
    let key = (root.to_path_buf(), analysis_key(source, markers));
    if let Some(cached) = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return *cached;
    }
    let result = run_python_analyzer(source, root, markers);
    let mut cache = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(key, result);
    result
}

fn analysis_key(source: &str, markers: &[&str]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    for marker in markers {
        hasher.update(marker.as_bytes());
        hasher.update([0u8]);
    }
    hasher.finalize().into()
}

fn cache() -> &'static Mutex<HashMap<(PathBuf, [u8; 32]), bool>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, [u8; 32]), bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn run_python_analyzer(source: &str, root: &Path, markers: &[&str]) -> bool {
    let mut command = verifier_env::normalized_command_at_root("python3", root);
    command
        .arg("-I")
        .arg("-S")
        .arg("-B")
        .arg("-c")
        .arg(PYTHON_ANALYZER_SCRIPT)
        .args(markers)
        .current_dir(isolated_cwd(root))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    remove_non_minimal_env(&mut command);
    let mut child = match bounded_process::spawn_child(&mut command) {
        Ok(child) => child,
        Err(_) => return false,
    };
    let mut stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = child.kill();
            return false;
        }
    };
    let input = source.as_bytes().to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
        let _ = stdin.flush();
    });
    let options = BoundedProcessOptions {
        stream_limit_bytes: MAX_OUTPUT_BYTES,
        ..BoundedProcessOptions::default()
    };
    let output =
        bounded_process::wait_with_timeout_and_options(child, TIMEOUT, || false, || false, options);
    let _ = writer.join();
    let Ok(output) = output else {
        return false;
    };
    output.kind == BoundedProcessOutcomeKind::Exited
        && output.status.is_some_and(|status| status.success())
        && output.stdout_dropped_bytes == 0
        && output.stderr_dropped_bytes == 0
        && output.stderr.is_empty()
        && output.stdout == b"PASS\n"
}

fn remove_non_minimal_env(command: &mut std::process::Command) {
    for (key, _) in std::env::vars_os() {
        let allowed = key
            .to_str()
            .is_some_and(|key| matches!(key, "PATH" | "LANG" | "LC_ALL" | "LC_CTYPE" | "TERM"));
        if !allowed {
            command.env_remove(key);
        }
    }
}

fn isolated_cwd(root: &Path) -> PathBuf {
    let temp = std::env::temp_dir();
    if path_is_within(&temp, root) {
        if let Some(parent) = root
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            return parent.to_path_buf();
        }
    }
    temp
}

fn path_is_within(candidate: &Path, root: &Path) -> bool {
    let candidate = candidate
        .canonicalize()
        .unwrap_or_else(|_| candidate.to_path_buf());
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    candidate.starts_with(root)
}
