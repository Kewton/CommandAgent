use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::bounded_process::{self, BoundedProcessOptions, BoundedProcessOutcomeKind};

const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(2);

const PYTHON_ANALYZER_SCRIPT: &str = r#"
import ast
import sys

UNKNOWN = object()
MISSING = object()

BUILTINS = {
    "print",
    "input",
    "open",
    "len",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "tuple",
    "dict",
    "set",
    "bytes",
    "sorted",
    "reversed",
    "enumerate",
    "zip",
    "sum",
    "min",
    "max",
    "abs",
    "round",
    "range",
    "isinstance",
    "repr",
    "map",
    "filter",
    "any",
    "all",
}

STRING_METHODS = {
    "strip",
    "lstrip",
    "rstrip",
    "upper",
    "lower",
    "title",
    "capitalize",
    "swapcase",
    "casefold",
    "replace",
    "split",
    "rsplit",
    "splitlines",
    "join",
    "find",
    "rfind",
    "index",
    "rindex",
    "count",
    "startswith",
    "endswith",
    "isdigit",
    "isalpha",
    "isalnum",
    "isspace",
    "islower",
    "isupper",
    "encode",
    "decode",
    "format",
    "format_map",
    "removeprefix",
    "removesuffix",
    "partition",
    "rpartition",
    "center",
    "ljust",
    "rjust",
    "zfill",
    "translate",
}

LIST_METHODS = {
    "append",
    "extend",
    "insert",
    "pop",
    "remove",
    "reverse",
    "sort",
    "copy",
    "clear",
    "count",
    "index",
}

DICT_METHODS = {
    "get",
    "items",
    "keys",
    "values",
    "pop",
    "popitem",
    "setdefault",
    "update",
    "copy",
    "clear",
}

SET_METHODS = {
    "add",
    "discard",
    "remove",
    "pop",
    "clear",
    "union",
    "intersection",
    "difference",
    "symmetric_difference",
    "issubset",
    "issuperset",
    "copy",
    "update",
}


class Val:
    __slots__ = ("tainted", "tag", "const", "func", "extra")

    def __init__(self, tainted=False, tag=None, const=UNKNOWN, func=None, extra=None):
        self.tainted = tainted
        self.tag = tag
        self.const = const
        self.func = func
        self.extra = extra if extra is not None else {}


def const_known(v):
    return v is not None and v.const is not UNKNOWN


def val_truth(v):
    if not const_known(v):
        return None
    try:
        return bool(v.const)
    except BaseException:
        return None


def iter_input(v):
    if v.tainted:
        return True
    if v.tag in ("stdin", "file_read"):
        return True
    if v.tag == "file" and v.extra.get("read"):
        return True
    return False


def arg_taint(v, starred):
    return v.tainted or (starred and iter_input(v))


def safe_const_equal(a, b):
    if a is UNKNOWN or b is UNKNOWN:
        return a is b
    try:
        return type(a) is type(b) and a == b
    except BaseException:
        return False


def merge_vals(a, b):
    if a is b:
        return a
    if a is None:
        return b
    if b is None:
        return a
    tag = a.tag if a.tag == b.tag else None
    extra = {}
    if tag is not None and a.extra == b.extra:
        extra = dict(a.extra)
    return Val(
        tainted=a.tainted or b.tainted,
        tag=tag,
        const=a.const if safe_const_equal(a.const, b.const) else UNKNOWN,
        func=a.func if a.func is b.func else None,
        extra=extra,
    )


class Env:
    def __init__(self, parent=None):
        self.values = {}
        self.parent = parent

    def get(self, name):
        env = self
        while env is not None:
            if name in env.values:
                return env.values[name]
            env = env.parent
        return MISSING

    def get_local(self, name):
        if name in self.values:
            return self.values[name]
        return MISSING

    def set(self, name, val):
        self.values[name] = val

    def clone_local(self):
        env = Env(self.parent)
        env.values = dict(self.values)
        return env


def merge_local_values(base, a, b):
    merged = {}
    names = set(base.values) | set(a.values) | set(b.values)
    for name in names:
        va = a.values.get(name, base.values.get(name, MISSING))
        vb = b.values.get(name, base.values.get(name, MISSING))
        if va is MISSING or vb is MISSING:
            continue
        merged[name] = merge_vals(va, vb)
    return merged


class FuncInfo:
    __slots__ = (
        "node",
        "def_env",
        "pos_names",
        "kwonly_names",
        "vararg",
        "kwarg",
        "pos_defaults",
        "kw_defaults",
        "stub",
    )

    def __init__(self, node, def_env):
        self.node = node
        self.def_env = def_env
        args = node.args
        self.pos_names = [a.arg for a in list(args.posonlyargs) + list(args.args)]
        self.kwonly_names = [a.arg for a in args.kwonlyargs]
        self.vararg = args.vararg.arg if args.vararg is not None else None
        self.kwarg = args.kwarg.arg if args.kwarg is not None else None
        self.pos_defaults = {}
        self.kw_defaults = {}
        self.stub = is_stub_body(node.body)


class Frame:
    __slots__ = ("returns",)

    def __init__(self):
        self.returns = []


class State:
    def __init__(self):
        self.output = False
        self.unsafe = False
        self.abrupt = False
        self.frames = []
        self.call_stack = []
        self.steps = 0

    def step(self):
        self.steps += 1
        if self.steps > 20000:
            self.unsafe = True

    def fail(self):
        self.unsafe = True


def is_stub_body(body):
    stmts = list(body)
    if (
        stmts
        and isinstance(stmts[0], ast.Expr)
        and isinstance(stmts[0].value, ast.Constant)
        and isinstance(stmts[0].value.value, str)
    ):
        stmts = stmts[1:]
    if not stmts:
        return True
    for stmt in stmts:
        if isinstance(stmt, ast.Pass):
            continue
        if (
            isinstance(stmt, ast.Expr)
            and isinstance(stmt.value, ast.Constant)
            and stmt.value.value is Ellipsis
        ):
            continue
        return False
    return True


def is_not_implemented(exc):
    node = exc
    while isinstance(node, ast.Call):
        node = node.func
    if isinstance(node, ast.Name):
        return node.id == "NotImplementedError"
    if isinstance(node, ast.Attribute):
        return node.attr == "NotImplementedError"
    return False


def known_empty_iterable(val):
    if not const_known(val):
        return False
    try:
        return isinstance(val.const, (list, tuple, str, bytes, dict, set)) and len(val.const) == 0
    except BaseException:
        return False


def known_nonempty_iterable(val):
    if val.tag == "argv":
        return True
    if not const_known(val):
        return False
    try:
        return isinstance(val.const, (list, tuple, str, bytes, dict, set)) and len(val.const) > 0
    except BaseException:
        return False


def child_blocks_break_scan(stmts):
    found = False

    def visit(node):
        nonlocal found
        if found:
            return
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)):
            return
        if isinstance(node, (ast.For, ast.While, ast.AsyncFor)):
            return
        if isinstance(node, ast.Break):
            found = True
            return
        for child in ast.iter_child_nodes(node):
            visit(child)

    for stmt in stmts:
        visit(stmt)
    return found


def has_loop_break(stmt):
    return child_blocks_break_scan(stmt.body)


def safe_len_const(value):
    if isinstance(value, (str, bytes, list, tuple, dict, set)):
        try:
            return len(value)
        except BaseException:
            return UNKNOWN
    return UNKNOWN


def compute_binop(op, a, b):
    if a is UNKNOWN or b is UNKNOWN:
        return UNKNOWN
    try:
        if isinstance(a, str) and isinstance(b, str) and isinstance(op, ast.Add):
            if len(a) + len(b) <= 4096:
                return a + b
            return UNKNOWN
        if isinstance(a, str) and isinstance(op, ast.Mod):
            if len(a) <= 4096:
                return a % b
            return UNKNOWN
        if isinstance(a, (int, float, bool)) and isinstance(b, (int, float, bool)):
            if isinstance(op, ast.Add):
                return a + b
            if isinstance(op, ast.Sub):
                return a - b
            if isinstance(op, ast.Mult):
                if isinstance(a, int) and isinstance(b, int) and abs(a) * abs(b) > 100000:
                    return UNKNOWN
                return a * b
            if isinstance(op, ast.FloorDiv) and b != 0:
                return a // b
            if isinstance(op, ast.Mod) and b != 0:
                return a % b
            if isinstance(op, ast.BitOr):
                return a | b
            if isinstance(op, ast.BitAnd):
                return a & b
    except BaseException:
        return UNKNOWN
    return UNKNOWN


def apply_compare(op, a, b):
    if isinstance(op, ast.Eq):
        return a == b
    if isinstance(op, ast.NotEq):
        return a != b
    if isinstance(op, ast.Is):
        return a is b
    if isinstance(op, ast.IsNot):
        return a is not b
    if isinstance(op, ast.Lt):
        return a < b
    if isinstance(op, ast.LtE):
        return a <= b
    if isinstance(op, ast.Gt):
        return a > b
    if isinstance(op, ast.GtE):
        return a >= b
    if isinstance(op, ast.In):
        return a in b
    if isinstance(op, ast.NotIn):
        return a not in b
    raise ValueError("unsupported compare")


def eval_arguments(node, env, state):
    args = []
    for arg in node.args:
        if state.abrupt:
            return args, []
        if isinstance(arg, ast.Starred):
            val = eval_expr(arg.value, env, state)
            args.append((val, True))
        else:
            val = eval_expr(arg, env, state)
            args.append((val, False))
    kws = []
    for kw in node.keywords:
        if state.abrupt:
            return args, kws
        val = eval_expr(kw.value, env, state)
        kws.append((kw.arg, val, kw.arg is None))
    return args, kws


def any_args_tainted(args, kws):
    for val, starred in args:
        if arg_taint(val, starred):
            return True
    for _name, val, double in kws:
        if arg_taint(val, double):
            return True
    return False


def eval_builtin(name, node, env, state):
    args, kws = eval_arguments(node, env, state)
    if state.unsafe or state.abrupt:
        return Val()
    if name == "print":
        if any_args_tainted(args, kws):
            state.output = True
        return Val(const=None)
    if name == "input":
        return Val(tainted=True)
    if name == "open":
        return eval_open(args, kws, state)
    if name == "len":
        if len(args) != 1 or args[0][1]:
            state.fail()
            return Val()
        val = args[0][0]
        const = safe_len_const(val.const) if const_known(val) else UNKNOWN
        return Val(tainted=False, const=const, tag="scalar")
    if name in ("str", "repr"):
        tainted = any_args_tainted(args, kws)
        const = args[0][0].const if len(args) == 1 and const_known(args[0][0]) and isinstance(args[0][0].const, str) else UNKNOWN
        return Val(tainted=tainted, tag="str", const=const)
    if name in ("int", "float", "bool"):
        tainted = any(v.tainted for v, _ in args) or any(v.tainted for _, v, _ in kws)
        return Val(tainted=tainted, tag="scalar")
    if name in ("list", "tuple", "set", "bytes"):
        tainted = any(v.tainted or iter_input(v) for v, _ in args) or any(
            v.tainted or (double and iter_input(v)) for _, v, double in kws
        )
        tag = {"list": "list", "tuple": "tuple", "set": "set", "bytes": "bytes"}[name]
        return Val(tainted=tainted, tag=tag)
    if name == "dict":
        tainted = any(v.tainted or iter_input(v) for v, _ in args) or any(
            v.tainted or (double and iter_input(v)) for _, v, double in kws
        )
        return Val(tainted=tainted, tag="dict")
    if name in ("sorted", "reversed", "enumerate", "zip"):
        tainted = any(v.tainted or iter_input(v) for v, _ in args)
        return Val(tainted=tainted, tag="list")
    if name in ("sum", "min", "max", "abs", "round", "any", "all"):
        tainted = any(v.tainted or iter_input(v) for v, _ in args)
        return Val(tainted=tainted, tag="scalar")
    if name in ("map", "filter"):
        tainted = any(v.tainted or iter_input(v) for v, _ in args[1:])
        return Val(tainted=tainted, tag="generator")
    if name == "range":
        const = UNKNOWN
        if all(const_known(v) and not s for v, s in args):
            try:
                r = range(*[v.const for v, _ in args])
                if len(r) == 0:
                    const = []
            except BaseException:
                const = UNKNOWN
        return Val(tainted=False, tag="range", const=const)
    if name == "isinstance":
        return Val(tainted=False, tag="scalar", const=UNKNOWN)
    state.fail()
    return Val()


def file_value_for_mode(mode_val, state):
    if mode_val is None:
        mode = "r"
    elif const_known(mode_val) and isinstance(mode_val.const, str):
        mode = mode_val.const
    else:
        state.fail()
        return Val()
    read = ("r" in mode) or ("+" in mode)
    write = any(ch in mode for ch in "wax+")
    if not read and not write:
        state.fail()
        return Val()
    return Val(tag="file", extra={"read": read, "write": write})


def eval_open(args, kws, state):
    if not args or any(starred for _, starred in args) or any(double for _, _, double in kws):
        state.fail()
        return Val()
    mode_val = None
    if len(args) >= 2:
        mode_val = args[1][0]
    for kw_name, kw_val, _ in kws:
        if kw_name == "mode":
            mode_val = kw_val
    return file_value_for_mode(mode_val, state)


def eval_expr(node, env, state):
    if state.unsafe or state.abrupt:
        return Val()
    state.step()
    if state.unsafe:
        return Val()
    if isinstance(node, ast.Constant):
        value = node.value
        if isinstance(value, str):
            return Val(const=value, tag="str")
        if isinstance(value, bytes):
            return Val(const=value, tag="bytes")
        return Val(const=value, tag="scalar")
    if isinstance(node, ast.Name):
        if node.id == "__doc__":
            return Val(const=None)
        if node.id == "__name__":
            return Val(const="__main__", tag="str")
        if node.id in ("__file__", "__package__", "__spec__"):
            return Val(const=None)
        val = env.get(node.id)
        if val is not MISSING:
            return val
        if node.id in BUILTINS:
            return Val(tag="builtin", extra={"name": node.id})
        state.fail()
        return Val()
    if isinstance(node, ast.Attribute):
        base = eval_expr(node.value, env, state)
        if state.unsafe:
            return Val()
        if node.attr == "__doc__":
            return Val(const=None)
        if base.tag == "sys":
            if node.attr == "argv":
                return Val(tainted=True, tag="argv")
            if node.attr == "stdin":
                return Val(tag="stdin")
            if node.attr == "stdout":
                return Val(tag="stdout")
            if node.attr == "stderr":
                return Val(tag="stderr")
            return Val(tag="unknown")
        if base.tag == "argparse":
            if node.attr == "ArgumentParser":
                return Val(tag="argparse_ctor")
            return Val(tag="unknown")
        if base.tag == "stdin" and node.attr == "buffer":
            return Val(tag="stdin")
        if base.tag == "pathlib":
            if node.attr in ("Path", "PurePath"):
                return Val(tag="path_ctor")
            return Val(tag="unknown")
        if base.tag in ("file", "parser", "stdout", "stderr", "module", "unknown"):
            if base.tag == "parser":
                return Val()
            return Val(tag="unknown")
        if base.tainted:
            return Val(tainted=True, tag=base.tag)
        return Val(tainted=False, tag=base.tag)
    if isinstance(node, ast.Subscript):
        base = eval_expr(node.value, env, state)
        if state.abrupt:
            return Val()
        idx = eval_expr(node.slice, env, state)
        if state.abrupt:
            return Val()
        return Val(tainted=base.tainted)
    if isinstance(node, ast.Slice):
        for part in (node.lower, node.upper, node.step):
            if part is not None:
                eval_expr(part, env, state)
                if state.abrupt:
                    return Val()
        return Val(tainted=False)
    if isinstance(node, ast.BinOp):
        left = eval_expr(node.left, env, state)
        if state.abrupt:
            return Val()
        right = eval_expr(node.right, env, state)
        if state.abrupt:
            return Val()
        tainted = left.tainted or right.tainted
        const = compute_binop(node.op, left.const, right.const)
        tag = "str" if left.tag == "str" and right.tag == "str" else "scalar"
        return Val(tainted=tainted, tag=tag, const=const)
    if isinstance(node, ast.UnaryOp):
        val = eval_expr(node.operand, env, state)
        if state.abrupt:
            return Val()
        const = UNKNOWN
        if const_known(val):
            try:
                if isinstance(node.op, ast.Not):
                    const = not val.const
                elif isinstance(node.op, ast.USub):
                    const = -val.const
                elif isinstance(node.op, ast.UAdd):
                    const = +val.const
                elif isinstance(node.op, ast.Invert):
                    const = ~val.const
            except BaseException:
                const = UNKNOWN
        return Val(tainted=val.tainted, tag=val.tag, const=const)
    if isinstance(node, ast.BoolOp):
        is_and = isinstance(node.op, ast.And)
        result = None
        acc_tainted = False
        for operand in node.values:
            value = eval_expr(operand, env, state)
            if state.unsafe or state.abrupt:
                return Val()
            acc_tainted = acc_tainted or value.tainted
            truth = val_truth(value)
            if is_and:
                if truth is False:
                    return Val(tainted=acc_tainted, const=value.const, tag=value.tag)
            else:
                if truth is True:
                    return Val(tainted=acc_tainted, const=value.const, tag=value.tag)
            result = value
        if result is None:
            return Val()
        return Val(tainted=acc_tainted, tag=result.tag, const=result.const)
    if isinstance(node, ast.Compare):
        left = eval_expr(node.left, env, state)
        acc_tainted = left.tainted
        const = UNKNOWN
        all_const = const_known(left)
        left_const = left.const
        final_const = UNKNOWN
        for op, comp_node in zip(node.ops, node.comparators):
            right = eval_expr(comp_node, env, state)
            if state.unsafe or state.abrupt:
                return Val()
            acc_tainted = acc_tainted or right.tainted
            if all_const and const_known(right):
                try:
                    ok = apply_compare(op, left_const, right.const)
                except BaseException:
                    all_const = False
                    ok = None
                if all_const:
                    if not ok:
                        return Val(tainted=acc_tainted, const=False)
                    left_const = right.const
                    final_const = True
            else:
                all_const = False
        if all_const:
            const = final_const
        return Val(tainted=acc_tainted, const=const, tag="scalar")
    if isinstance(node, ast.IfExp):
        test = eval_expr(node.test, env, state)
        if state.abrupt:
            return Val()
        truth = val_truth(test)
        if truth is True:
            return eval_expr(node.body, env, state)
        if truth is False:
            return eval_expr(node.orelse, env, state)
        body = eval_expr(node.body, env, state)
        if state.abrupt:
            return Val()
        orelse = eval_expr(node.orelse, env, state)
        if state.abrupt:
            return Val()
        return merge_vals(body, orelse)
    if isinstance(node, ast.Call):
        return eval_call(node, env, state)
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        vals = []
        tainted = False
        all_const = True
        for elt in node.elts:
            if isinstance(elt, ast.Starred):
                val = eval_expr(elt.value, env, state)
                if state.abrupt:
                    return Val()
                tainted = tainted or iter_input(val)
                all_const = False
            else:
                val = eval_expr(elt, env, state)
                if state.abrupt:
                    return Val()
                tainted = tainted or val.tainted
                if not const_known(val):
                    all_const = False
                else:
                    vals.append(val.const)
        tag = "list" if isinstance(node, ast.List) else "tuple" if isinstance(node, ast.Tuple) else "set"
        const = UNKNOWN
        if all_const and len(vals) <= 256:
            try:
                if tag == "list":
                    const = list(vals)
                elif tag == "tuple":
                    const = tuple(vals)
                else:
                    const = set(vals)
            except BaseException:
                const = UNKNOWN
        return Val(tainted=tainted, tag=tag, const=const)
    if isinstance(node, ast.Dict):
        tainted = False
        all_const = True
        keys = []
        vals = []
        for key, val_node in zip(node.keys, node.values):
            if key is None:
                val = eval_expr(val_node, env, state)
                if state.abrupt:
                    return Val()
                tainted = tainted or iter_input(val)
                all_const = False
                continue
            key_val = eval_expr(key, env, state)
            if state.abrupt:
                return Val()
            val = eval_expr(val_node, env, state)
            if state.abrupt:
                return Val()
            tainted = tainted or key_val.tainted or val.tainted
            if const_known(key_val) and const_known(val):
                keys.append(key_val.const)
                vals.append(val.const)
            else:
                all_const = False
        const = UNKNOWN
        if all_const:
            try:
                const = dict(zip(keys, vals))
            except BaseException:
                const = UNKNOWN
        return Val(tainted=tainted, tag="dict", const=const)
    if isinstance(node, (ast.ListComp, ast.SetComp, ast.GeneratorExp, ast.DictComp)):
        return eval_comprehension(node, env, state)
    if isinstance(node, ast.JoinedStr):
        tainted = False
        for value in node.values:
            val = eval_expr(value, env, state)
            if state.abrupt:
                return Val()
            tainted = tainted or val.tainted
        return Val(tainted=tainted, tag="str")
    if isinstance(node, ast.FormattedValue):
        val = eval_expr(node.value, env, state)
        if state.abrupt:
            return Val()
        tainted = val.tainted
        if node.format_spec is not None:
            spec = eval_expr(node.format_spec, env, state)
            if state.abrupt:
                return Val()
            tainted = tainted or spec.tainted
        return Val(tainted=tainted, tag="str")
    if isinstance(node, ast.NamedExpr):
        val = eval_expr(node.value, env, state)
        if state.abrupt:
            return Val()
        assign_target(node.target, val, env, state)
        return val
    if isinstance(node, ast.Starred):
        return eval_expr(node.value, env, state)
    state.fail()
    return Val()


def eval_comprehension(node, env, state):
    local = Env(env)
    tainted = False
    for gen in node.generators:
        iter_val = eval_expr(gen.iter, local, state)
        if state.abrupt:
            return Val()
        if known_empty_iterable(iter_val):
            return Val(tainted=False, tag="list", const=[])
        input_iter = iter_input(iter_val)
        assign_target(gen.target, Val(tainted=input_iter), local, state)
        for cond in gen.ifs:
            cond_val = eval_expr(cond, local, state)
            if state.abrupt:
                return Val()
            if val_truth(cond_val) is False:
                return Val(tainted=False, tag="list", const=[])
    if isinstance(node, ast.DictComp):
        key = eval_expr(node.key, local, state)
        if state.abrupt:
            return Val()
        value = eval_expr(node.value, local, state)
        if state.abrupt:
            return Val()
        tainted = tainted or key.tainted or value.tainted
    else:
        elt = eval_expr(node.elt, local, state)
        if state.abrupt:
            return Val()
        tainted = tainted or elt.tainted
    if isinstance(node, ast.DictComp):
        tag = "dict"
    elif isinstance(node, ast.SetComp):
        tag = "set"
    elif isinstance(node, ast.GeneratorExp):
        tag = "generator"
    else:
        tag = "list"
    return Val(tainted=tainted, tag=tag)


def assign_target(target, val, env, state):
    if isinstance(target, ast.Name):
        env.set(target.id, val)
    elif isinstance(target, (ast.Tuple, ast.List)):
        if isinstance(val, Val) and val.tag in ("tuple", "list") and const_known(val):
            try:
                items = list(val.const)
                for idx, elt in enumerate(target.elts):
                    if isinstance(elt, ast.Starred):
                        assign_target(elt.value, Val(tainted=val.tainted, tag="list"), env, state)
                    elif idx < len(items):
                        assign_target(elt, Val(tainted=val.tainted, const=items[idx]), env, state)
                    else:
                        assign_target(elt, Val(tainted=val.tainted), env, state)
                return
            except BaseException:
                pass
        for elt in target.elts:
            if isinstance(elt, ast.Starred):
                assign_target(elt.value, Val(tainted=val.tainted, tag="list"), env, state)
            else:
                assign_target(elt, Val(tainted=val.tainted), env, state)
    elif isinstance(target, ast.Starred):
        assign_target(target.value, val, env, state)
    elif isinstance(target, ast.Subscript):
        base = eval_expr(target.value, env, state)
        if state.abrupt:
            return
        idx = eval_expr(target.slice, env, state)
        if state.abrupt:
            return
        if base.tag in ("dict", "list", "set", None):
            if val.tainted:
                base.tainted = True
        else:
            state.fail()
    else:
        state.fail()


def eval_call(node, env, state):
    if state.unsafe or state.abrupt:
        return Val()
    func = node.func
    if isinstance(func, ast.Name):
        name = func.id
        bound = env.get(name)
        if bound is not MISSING:
            if bound.tag == "func":
                return call_func(bound.func, node, env, state)
            if bound.tag == "argparse_ctor":
                eval_arguments(node, env, state)
                if state.abrupt:
                    return Val()
                return Val(tag="parser")
            if bound.tag == "path_ctor":
                args, kws = eval_arguments(node, env, state)
                if state.unsafe or state.abrupt:
                    return Val()
                return Val(tainted=any_args_tainted(args, kws), tag="path")
            if bound.tag == "builtin":
                return eval_builtin(bound.extra.get("name"), node, env, state)
            state.fail()
            return Val()
        if name in BUILTINS:
            return eval_builtin(name, node, env, state)
        state.fail()
        return Val()
    if isinstance(func, ast.Attribute):
        receiver = eval_expr(func.value, env, state)
        if state.unsafe or state.abrupt:
            return Val()
        args, kws = eval_arguments(node, env, state)
        if state.unsafe or state.abrupt:
            return Val()
        method = func.attr
        if receiver.tag == "argparse":
            if method == "ArgumentParser":
                return Val(tag="parser")
            state.fail()
            return Val()
        if receiver.tag == "sys":
            if method in ("exit", "_exit"):
                state.abrupt = True
                return Val()
            state.fail()
            return Val()
        if receiver.tag == "pathlib":
            if method in ("Path", "PurePath"):
                return Val(tainted=any_args_tainted(args, kws), tag="path")
            state.fail()
            return Val()
        if receiver.tag == "path":
            return eval_path_method(receiver, method, args, kws, state)
        if receiver.tag == "parser":
            return eval_parser_method(method, state)
        if receiver.tag == "stdout":
            if method == "write":
                if any_args_tainted(args, kws):
                    state.output = True
                return Val(const=None)
            if method in ("flush", "close"):
                return Val(const=None)
            state.fail()
            return Val()
        if receiver.tag == "stderr":
            if method in ("write", "flush", "close"):
                return Val(const=None)
            state.fail()
            return Val()
        if receiver.tag == "stdin":
            if method in ("read", "readline", "readlines"):
                return Val(tainted=True)
            if method in ("close", "flush"):
                return Val(const=None)
            state.fail()
            return Val()
        if receiver.tag == "file":
            if method in ("read", "readline", "readlines"):
                if receiver.extra.get("read"):
                    return Val(tainted=True)
                state.fail()
                return Val()
            if method == "write":
                if not receiver.extra.get("write"):
                    state.fail()
                    return Val()
                if any_args_tainted(args, kws):
                    state.output = True
                return Val(const=None)
            if method == "close":
                receiver.extra["read"] = False
                receiver.extra["write"] = False
                return Val(const=None)
            if method == "flush":
                return Val(const=None)
            state.fail()
            return Val()
        if receiver.tag in ("module", "unknown", "dynamic", "sys", "argparse_ctor"):
            state.fail()
            return Val()
        return eval_value_method(receiver, method, args, kws, state)
    state.fail()
    return Val()


def eval_path_method(receiver, method, args, kws, state):
    if method in ("read_text", "read_bytes"):
        return Val(tainted=True)
    if method in ("write_text", "write_bytes"):
        if any_args_tainted(args, kws):
            state.output = True
        return Val(const=None)
    if method == "open":
        mode_val = None
        if args:
            mode_val = args[0][0]
        for kw_name, kw_val, _ in kws:
            if kw_name == "mode":
                mode_val = kw_val
        return file_value_for_mode(mode_val, state)
    if method in ("exists", "is_file", "is_dir", "is_symlink", "is_absolute", "samefile"):
        return Val(tainted=False, tag="scalar")
    if method in ("resolve", "absolute", "with_name", "with_suffix", "joinpath", "expanduser"):
        return Val(tainted=receiver.tainted or any_args_tainted(args, kws), tag="path")
    state.fail()
    return Val()


def eval_parser_method(method, state):
    if method == "parse_args":
        return Val(tainted=True)
    if method in ("add_argument", "set_defaults"):
        return Val()
    if method in ("add_argument_group", "add_mutually_exclusive_group", "add_subparsers", "add_parser"):
        return Val(tag="parser")
    if method in ("print_help", "print_usage"):
        return Val()
    if method in ("format_help", "format_usage"):
        return Val(tag="str")
    if method == "error":
        state.abrupt = True
        return Val()
    state.fail()
    return Val()


def eval_value_method(receiver, method, args, kws, state):
    any_taint = any_args_tainted(args, kws)
    if method in STRING_METHODS:
        tainted = receiver.tainted or any_taint
        if method == "join":
            tainted = tainted or any(
                v.tainted or iter_input(v) for v, _ in args
            )
        tag = "str"
        if method in ("startswith", "endswith", "isdigit", "isalpha", "isalnum", "isspace", "islower", "isupper"):
            tag = "scalar"
        if method in ("split", "rsplit", "splitlines"):
            tag = "list"
        if method in ("find", "rfind", "index", "rindex", "count"):
            tag = "scalar"
        if method in ("encode",):
            tag = "bytes"
        if method in ("partition", "rpartition"):
            tag = "tuple"
        return Val(tainted=tainted, tag=tag)
    if method in LIST_METHODS:
        if method in ("append", "extend", "insert", "remove"):
            mutating_taint = any_taint
            if method == "extend":
                mutating_taint = mutating_taint or any(iter_input(v) for v, _ in args)
            if mutating_taint:
                receiver.tainted = True
            return Val(const=None)
        if method in ("sort", "reverse"):
            return Val(const=None)
        if method == "clear":
            receiver.tainted = False
            return Val(const=None)
        if method == "copy":
            return Val(tainted=receiver.tainted, tag="list")
        if method == "pop":
            return Val(tainted=receiver.tainted)
        if method in ("count", "index"):
            return Val(tainted=receiver.tainted or any_taint, tag="scalar")
    if method in DICT_METHODS:
        if method in ("update", "setdefault"):
            if any_taint or (method == "update" and any(iter_input(v) for v, _ in args)):
                receiver.tainted = True
            if method == "update":
                return Val(const=None)
            vals = list(args)
            if vals:
                return Val(tainted=receiver.tainted)
            return Val(tainted=receiver.tainted)
        if method == "get":
            return Val(tainted=receiver.tainted or any_taint)
        if method in ("items", "keys", "values"):
            return Val(tainted=receiver.tainted, tag="list")
        if method == "pop":
            return Val(tainted=receiver.tainted)
        if method == "clear":
            receiver.tainted = False
            return Val(const=None)
        if method == "copy":
            return Val(tainted=receiver.tainted, tag="dict")
        if method == "popitem":
            return Val(tainted=receiver.tainted, tag="tuple")
    if method in SET_METHODS:
        if method in ("add", "update", "discard", "remove"):
            mutating_taint = any_taint
            if method == "update":
                mutating_taint = mutating_taint or any(iter_input(v) for v, _ in args)
            if mutating_taint:
                receiver.tainted = True
            return Val(const=None)
        if method == "clear":
            receiver.tainted = False
            return Val(const=None)
        if method == "copy":
            return Val(tainted=receiver.tainted, tag="set")
        if method == "pop":
            return Val(tainted=receiver.tainted)
        if method in ("union", "intersection", "difference", "symmetric_difference"):
            return Val(
                tainted=receiver.tainted
                or any_taint
                or any(iter_input(v) for v, _ in args),
                tag="set",
            )
        if method in ("issubset", "issuperset"):
            return Val(tainted=receiver.tainted or any_taint, tag="scalar")
    state.fail()
    return Val()


def bind_params(finfo, node, env, state):
    args, kws = eval_arguments(node, env, state)
    if state.unsafe or state.abrupt:
        return None
    local = Env(finfo.def_env)
    assigned = set()
    pos_idx = 0
    for val, starred in args:
        if starred:
            tainted = val.tainted or iter_input(val)
            for name in finfo.pos_names:
                if name not in assigned:
                    local.set(name, Val(tainted=tainted))
                    assigned.add(name)
            if finfo.vararg is not None:
                local.set(finfo.vararg, Val(tainted=tainted, tag="tuple"))
                assigned.add(finfo.vararg)
            continue
        if pos_idx < len(finfo.pos_names):
            name = finfo.pos_names[pos_idx]
            local.set(name, val)
            assigned.add(name)
        elif finfo.vararg is not None:
            prev = local.get_local(finfo.vararg)
            tainted = val.tainted or (prev is not MISSING and prev.tainted)
            local.set(finfo.vararg, Val(tainted=tainted, tag="tuple"))
            assigned.add(finfo.vararg)
        else:
            state.fail()
            return None
        pos_idx += 1
    for name, val, double in kws:
        if double:
            tainted = val.tainted or iter_input(val)
            if tainted:
                for pname in finfo.pos_names + finfo.kwonly_names:
                    if pname not in assigned:
                        local.set(pname, Val(tainted=True))
                        assigned.add(pname)
                if finfo.kwarg is not None:
                    local.set(finfo.kwarg, Val(tainted=True, tag="dict"))
                    assigned.add(finfo.kwarg)
            continue
        if name in finfo.pos_names or name in finfo.kwonly_names:
            local.set(name, val)
            assigned.add(name)
        elif finfo.kwarg is not None:
            prev = local.get_local(finfo.kwarg)
            tainted = val.tainted or (prev is not MISSING and prev.tainted)
            local.set(finfo.kwarg, Val(tainted=tainted, tag="dict"))
            assigned.add(finfo.kwarg)
        else:
            state.fail()
            return None
    for name in finfo.pos_names:
        if name in assigned:
            continue
        if name in finfo.pos_defaults:
            local.set(name, finfo.pos_defaults[name])
            assigned.add(name)
        else:
            state.fail()
            return None
    for name in finfo.kwonly_names:
        if name in assigned:
            continue
        if name in finfo.kw_defaults:
            local.set(name, finfo.kw_defaults[name])
            assigned.add(name)
        else:
            state.fail()
            return None
    if finfo.vararg is not None and finfo.vararg not in local.values:
        local.set(finfo.vararg, Val(tag="tuple"))
    if finfo.kwarg is not None and finfo.kwarg not in local.values:
        local.set(finfo.kwarg, Val(tag="dict"))
    return local


def call_func(finfo, node, env, state):
    if finfo.stub:
        state.fail()
        return Val()
    if len(state.call_stack) >= 16:
        state.fail()
        return Val()
    local = bind_params(finfo, node, env, state)
    if local is None or state.unsafe or state.abrupt:
        return Val()
    frame = Frame()
    state.frames.append(frame)
    state.call_stack.append(finfo.node)
    flow = exec_block(finfo.node.body, local, state)
    state.call_stack.pop()
    state.frames.pop()
    if flow in ("raise", "halt") and not frame.returns and not state.unsafe:
        state.abrupt = True
        return Val()
    if not frame.returns:
        return Val(const=None)
    tainted = any(v.tainted for v in frame.returns)
    tags = {v.tag for v in frame.returns}
    tag = next(iter(tags)) if len(tags) == 1 else None
    consts = [v.const for v in frame.returns]
    const = consts[0]
    for c in consts[1:]:
        if not safe_const_equal(const, c):
            const = UNKNOWN
            break
    return Val(tainted=tainted, tag=tag, const=const)


def consume_abrupt(state):
    if state.abrupt:
        state.abrupt = False
        return True
    return False


def exec_block(stmts, env, state):
    for stmt in stmts:
        if state.unsafe:
            return "halt"
        flow = exec_stmt(stmt, env, state)
        if flow != "normal":
            return flow
    return "normal"


def exec_stmt(stmt, env, state):
    if state.unsafe:
        return "halt"
    if consume_abrupt(state):
        return "raise"
    state.step()
    if state.unsafe:
        return "halt"
    if isinstance(stmt, ast.Expr):
        eval_expr(stmt.value, env, state)
        if consume_abrupt(state):
            return "raise"
        return "normal"
    if isinstance(stmt, ast.Pass):
        return "normal"
    if isinstance(stmt, ast.Assign):
        val = eval_expr(stmt.value, env, state)
        if consume_abrupt(state):
            return "raise"
        for target in stmt.targets:
            assign_target(target, val, env, state)
        return "normal"
    if isinstance(stmt, ast.AnnAssign):
        val = eval_expr(stmt.value, env, state) if stmt.value is not None else Val(const=None)
        if consume_abrupt(state):
            return "raise"
        assign_target(stmt.target, val, env, state)
        return "normal"
    if isinstance(stmt, ast.AugAssign):
        current = eval_expr(stmt.target, env, state)
        if consume_abrupt(state):
            return "raise"
        val = eval_expr(stmt.value, env, state)
        if consume_abrupt(state):
            return "raise"
        combined = Val(tainted=current.tainted or val.tainted)
        assign_target(stmt.target, combined, env, state)
        return "normal"
    if isinstance(stmt, ast.Import):
        for alias in stmt.names:
            if alias.name == "sys":
                env.set(alias.asname or "sys", Val(tag="sys"))
            elif alias.name == "argparse":
                env.set(alias.asname or "argparse", Val(tag="argparse"))
            elif alias.name == "pathlib":
                env.set(alias.asname or "pathlib", Val(tag="pathlib"))
            else:
                top = alias.name.split(".")[0]
                env.set(alias.asname or top, Val(tag="module", extra={"name": alias.name}))
        return "normal"
    if isinstance(stmt, ast.ImportFrom):
        if stmt.level not in (0, None):
            state.fail()
            return "halt"
        module = stmt.module or ""
        for alias in stmt.names:
            if alias.name == "*":
                state.fail()
                return "halt"
            local_name = alias.asname or alias.name
            if module == "sys":
                if alias.name == "argv":
                    env.set(local_name, Val(tainted=True, tag="argv"))
                elif alias.name == "stdin":
                    env.set(local_name, Val(tag="stdin"))
                elif alias.name == "stdout":
                    env.set(local_name, Val(tag="stdout"))
                elif alias.name == "stderr":
                    env.set(local_name, Val(tag="stderr"))
                else:
                    env.set(local_name, Val(tag="unknown"))
            elif module == "argparse":
                if alias.name == "ArgumentParser":
                    env.set(local_name, Val(tag="argparse_ctor"))
                else:
                    env.set(local_name, Val(tag="unknown"))
            elif module == "pathlib":
                if alias.name in ("Path", "PurePath"):
                    env.set(local_name, Val(tag="path_ctor"))
                else:
                    env.set(local_name, Val(tag="unknown"))
            else:
                env.set(local_name, Val(tag="module", extra={"name": module + "." + alias.name}))
        return "normal"
    if isinstance(stmt, ast.FunctionDef):
        if stmt.decorator_list:
            state.fail()
            return "halt"
        info = FuncInfo(stmt, env)
        defaults = []
        for default in stmt.args.defaults:
            defaults.append(eval_expr(default, env, state))
            if consume_abrupt(state):
                return "raise"
        offset = len(info.pos_names) - len(defaults)
        for i, val in enumerate(defaults):
            info.pos_defaults[info.pos_names[offset + i]] = val
        for name, default_node in zip(info.kwonly_names, stmt.args.kw_defaults):
            if default_node is not None:
                val = eval_expr(default_node, env, state)
                if consume_abrupt(state):
                    return "raise"
                info.kw_defaults[name] = val
        if state.unsafe:
            return "halt"
        env.set(stmt.name, Val(tag="func", func=info))
        return "normal"
    if isinstance(stmt, ast.AsyncFunctionDef):
        state.fail()
        return "halt"
    if isinstance(stmt, ast.ClassDef):
        state.fail()
        return "halt"
    if isinstance(stmt, ast.Return):
        val = eval_expr(stmt.value, env, state) if stmt.value is not None else Val(const=None)
        if consume_abrupt(state):
            return "raise"
        if state.frames:
            state.frames[-1].returns.append(val)
        return "return"
    if isinstance(stmt, ast.Raise):
        if is_not_implemented(stmt.exc):
            state.fail()
            return "halt"
        return "raise"
    if isinstance(stmt, ast.If):
        test = eval_expr(stmt.test, env, state)
        if consume_abrupt(state):
            return "raise"
        truth = val_truth(test)
        if truth is True:
            return exec_block(stmt.body, env, state)
        if truth is False:
            return exec_block(stmt.orelse, env, state)
        env_a = env.clone_local()
        flow_a = exec_block(stmt.body, env_a, state)
        env_b = env.clone_local()
        flow_b = exec_block(stmt.orelse, env_b, state)
        normals = []
        if flow_a == "normal":
            normals.append(env_a)
        if flow_b == "normal":
            normals.append(env_b)
        if not normals:
            if flow_a == flow_b:
                return flow_a
            return "halt"
        if len(normals) == 1:
            env.values = normals[0].values
        else:
            env.values = merge_local_values(env, normals[0], normals[1])
        return "normal"
    if isinstance(stmt, ast.For) or (hasattr(ast, "AsyncFor") and isinstance(stmt, ast.AsyncFor)):
        if isinstance(stmt, ast.AsyncFor):
            state.fail()
            return "halt"
        if stmt.orelse:
            state.fail()
            return "halt"
        iter_val = eval_expr(stmt.iter, env, state)
        if consume_abrupt(state):
            return "raise"
        if known_empty_iterable(iter_val):
            return "normal"
        elem_taint = iter_input(iter_val)
        env_loop = env.clone_local()
        assign_target(stmt.target, Val(tainted=elem_taint), env_loop, state)
        flow = exec_block(stmt.body, env_loop, state)
        if flow == "break":
            env.values = merge_local_values(env, env, env_loop)
            return "normal"
        if flow in ("return", "raise", "halt"):
            if known_nonempty_iterable(iter_val):
                return flow
            return "normal"
        env.values = merge_local_values(env, env, env_loop)
        return "normal"
    if isinstance(stmt, ast.While):
        if stmt.orelse:
            state.fail()
            return "halt"
        test = eval_expr(stmt.test, env, state)
        if consume_abrupt(state):
            return "raise"
        truth = val_truth(test)
        if truth is False:
            return "normal"
        env_loop = env.clone_local()
        flow = exec_block(stmt.body, env_loop, state)
        break_possible = has_loop_break(stmt)
        if truth is True and not break_possible:
            if flow in ("return", "raise"):
                return flow
            return "halt"
        if flow in ("return", "raise"):
            if truth is True:
                return flow
            return "normal"
        env.values = merge_local_values(env, env, env_loop)
        return "normal"
    if isinstance(stmt, ast.With) or (hasattr(ast, "AsyncWith") and isinstance(stmt, ast.AsyncWith)):
        if isinstance(stmt, ast.AsyncWith):
            state.fail()
            return "halt"
        contexts = []
        for item in stmt.items:
            ctx = eval_expr(item.context_expr, env, state)
            if consume_abrupt(state):
                return "raise"
            if ctx.tag not in ("file", "stdin"):
                state.fail()
                return "halt"
            contexts.append(ctx)
            if item.optional_vars is not None:
                assign_target(item.optional_vars, ctx, env, state)
        flow = exec_block(stmt.body, env, state)
        for ctx in contexts:
            if ctx.tag == "file":
                ctx.extra["read"] = False
                ctx.extra["write"] = False
        return flow
    if type(stmt).__name__ in ("Try", "TryStar"):
        state.fail()
        return "halt"
    if isinstance(stmt, ast.Assert):
        test = eval_expr(stmt.test, env, state)
        if consume_abrupt(state):
            return "raise"
        truth = val_truth(test)
        if truth is False:
            if stmt.msg is not None:
                eval_expr(stmt.msg, env, state)
                if consume_abrupt(state):
                    return "raise"
            return "raise"
        if truth is None and stmt.msg is not None:
            eval_expr(stmt.msg, env, state)
            if consume_abrupt(state):
                return "raise"
        return "normal"
    if isinstance(stmt, ast.Break):
        return "break"
    if isinstance(stmt, ast.Continue):
        return "continue"
    if isinstance(stmt, (ast.Global, ast.Nonlocal, ast.Delete)):
        state.fail()
        return "halt"
    if hasattr(ast, "Match") and isinstance(stmt, ast.Match):
        state.fail()
        return "halt"
    state.fail()
    return "halt"


def main():
    data = sys.stdin.buffer.read()
    try:
        text = data.decode("utf-8")
    except BaseException:
        print("KEEP")
        return
    if text.startswith("\ufeff"):
        text = text[1:]
    if "\x00" in text:
        print("KEEP")
        return
    try:
        tree = ast.parse(text)
    except BaseException:
        print("KEEP")
        return
    try:
        env = Env()
        env.set("__name__", Val(const="__main__", tag="str"))
        env.set("__doc__", Val(const=None))
        state = State()
        exec_block(tree.body, env, state)
        if state.unsafe or not state.output:
            print("KEEP")
        else:
            print("PASS")
    except BaseException:
        print("KEEP")


main()
"#;

pub(super) fn confirmed_input_processing(source: &str, root: &Path) -> bool {
    let path_var = std::env::var_os("PATH");
    confirmed_input_processing_with_path(source, root, path_var.as_deref())
}

fn confirmed_input_processing_with_path(
    source: &str,
    root: &Path,
    path_var: Option<&OsStr>,
) -> bool {
    if source.len() > MAX_SOURCE_BYTES || source.as_bytes().contains(&0) {
        return false;
    }
    let entries = safe_path_entries(path_var, root);
    let Some(python) = find_python3_in_entries(&entries, root) else {
        return false;
    };
    let key = (root.to_path_buf(), analysis_key(source, path_var));
    if let Some(cached) = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return *cached;
    }
    let result = run_python_analyzer(source, root, &python, &entries);
    let mut cache = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(key, result);
    result
}

fn analysis_key(source: &str, path_var: Option<&OsStr>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update([0u8]);
    if let Some(path_var) = path_var {
        hasher.update(path_var.to_string_lossy().as_bytes());
    }
    hasher.finalize().into()
}

fn cache() -> &'static Mutex<HashMap<(PathBuf, [u8; 32]), bool>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, [u8; 32]), bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn safe_path_entries(path_var: Option<&OsStr>, root: &Path) -> Vec<PathBuf> {
    let Some(path_var) = path_var else {
        return Vec::new();
    };
    let root_lexical = normalize_lexical(root);
    let root_canonical = root.canonicalize().unwrap_or_else(|_| root_lexical.clone());
    let mut entries = Vec::new();
    for entry in std::env::split_paths(path_var) {
        if entry.as_os_str().is_empty() || !entry.is_absolute() {
            continue;
        }
        let entry_lexical = normalize_lexical(&entry);
        if entry_lexical.starts_with(&root_lexical) || entry_lexical.starts_with(&root_canonical) {
            continue;
        }
        if let Ok(entry_canonical) = entry.canonicalize() {
            if entry_canonical.starts_with(&root_lexical)
                || entry_canonical.starts_with(&root_canonical)
            {
                continue;
            }
        }
        if link_points_inside(&entry, &root_lexical, &root_canonical) {
            continue;
        }
        entries.push(entry);
    }
    entries
}

fn find_python3_in_entries(entries: &[PathBuf], root: &Path) -> Option<PathBuf> {
    let root_lexical = normalize_lexical(root);
    let root_canonical = root.canonicalize().unwrap_or_else(|_| root_lexical.clone());
    for entry in entries {
        let candidate = entry.join("python3");
        if !candidate.is_file() {
            continue;
        }
        let Ok(resolved) = candidate.canonicalize() else {
            continue;
        };
        if !resolved.is_absolute() {
            continue;
        }
        if resolved.starts_with(&root_lexical) || resolved.starts_with(&root_canonical) {
            continue;
        }
        if link_points_inside(&candidate, &root_lexical, &root_canonical) {
            continue;
        }
        if !is_executable(&resolved) {
            continue;
        }
        return Some(resolved);
    }
    None
}

fn link_points_inside(path: &Path, root_lexical: &Path, root_canonical: &Path) -> bool {
    let Ok(target) = std::fs::read_link(path) else {
        return false;
    };
    let target_path = if target.is_absolute() {
        normalize_lexical(&target)
    } else {
        normalize_lexical(&path.parent().unwrap_or(Path::new("")).join(target))
    };
    if target_path.starts_with(root_lexical) || target_path.starts_with(root_canonical) {
        return true;
    }
    target_path.canonicalize().is_ok_and(|resolved| {
        resolved.starts_with(root_lexical) || resolved.starts_with(root_canonical)
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

fn run_python_analyzer(source: &str, root: &Path, python: &Path, path_entries: &[PathBuf]) -> bool {
    let mut command = std::process::Command::new(python);
    command
        .arg("-I")
        .arg("-S")
        .arg("-B")
        .arg("-c")
        .arg(PYTHON_ANALYZER_SCRIPT)
        .current_dir(isolated_cwd(root))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    remove_non_minimal_env(&mut command);
    if let Ok(path) = std::env::join_paths(path_entries) {
        command.env("PATH", path);
    }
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
            .is_some_and(|key| matches!(key, "LANG" | "LC_ALL" | "LC_CTYPE" | "TERM"));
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
    let candidate = normalize_lexical(candidate);
    let root = normalize_lexical(root);
    if candidate.starts_with(&root) {
        return true;
    }
    let candidate = candidate
        .canonicalize()
        .unwrap_or_else(|_| candidate.clone());
    let root = root.canonicalize().unwrap_or(root);
    candidate.starts_with(root)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fake_python_fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/issue1542-docstring-scaffold-phrase/fixtures/fake_python3.sh")
    }

    #[test]
    fn python3_inside_work_folder_is_never_run() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        symlink(fake_python_fixture(), bin.join("python3")).unwrap();
        let sentinel = bin.join("python3_ran");
        let source = "import sys\nprint(sys.argv[1].upper())\n";
        let fake_only = std::env::join_paths([&bin]).unwrap();
        assert!(!confirmed_input_processing_with_path(
            source,
            root.path(),
            Some(fake_only.as_os_str())
        ));
        assert!(!sentinel.exists());

        let Some(real_path) = std::env::var_os("PATH") else {
            return;
        };
        let mut entries = vec![bin];
        entries.extend(std::env::split_paths(&real_path));
        let combined = std::env::join_paths(entries).unwrap();
        assert!(confirmed_input_processing_with_path(
            source,
            root.path(),
            Some(combined.as_os_str())
        ));
        assert!(!sentinel.exists());
    }

    #[test]
    fn python3_link_target_inside_work_folder_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let inside_bin = root.path().join("venv/bin");
        std::fs::create_dir_all(&inside_bin).unwrap();
        symlink(fake_python_fixture(), inside_bin.join("python3")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(inside_bin.join("python3"), outside.path().join("python3")).unwrap();
        let path = std::env::join_paths([outside.path()]).unwrap();
        let entries = safe_path_entries(Some(path.as_os_str()), root.path());
        assert!(find_python3_in_entries(&entries, root.path()).is_none());
    }
}
