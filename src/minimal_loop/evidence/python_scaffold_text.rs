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
const MAX_BATCH_SOURCES: usize = 256;
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

const PYTHON_ANALYZER_SCRIPT: &str = r#"
M = "hello world"
OTHER = ("todo", "placeholder", "coming soon", "press any key", "start screen", "title screen")
KEYS = {"help", "description", "epilog", "usage"}
PRET = {"add_argument_group", "add_mutually_exclusive_group", "add_subparsers", "add_parser"}
LOW = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")
import ast, io, json, sys, tokenize
def low(s):
    return s.translate(LOW)
def tnames(t):
    if isinstance(t, ast.Name): return [t.id]
    if isinstance(t, (ast.Tuple, ast.List)): return [n for e in t.elts for n in tnames(e)]
    return tnames(t.value) if isinstance(t, ast.Starred) else [x.id for x in ast.walk(t) if isinstance(x, ast.Name)][:1]
def scope_for(body, parent=None, params=()):
    sc = {"p": parent, "a": {}, "n": set(params)}
    def visit(n):
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)): sc["n"].add(n.name); return
        if isinstance(n, ast.Lambda): return
        if isinstance(n, ast.Assign):
            for t in n.targets: sc["a"].setdefault(t.id, []).append(n.value) if isinstance(t, ast.Name) else sc["n"].update(tnames(t))
        elif isinstance(n, ast.AnnAssign) and isinstance(n.target, ast.Name) and n.value is not None: sc["a"].setdefault(n.target.id, []).append(n.value)
        elif isinstance(n, (ast.AnnAssign, ast.AugAssign, ast.For, ast.AsyncFor)): sc["n"].update(tnames(n.target))
        elif isinstance(n, (ast.With, ast.AsyncWith)): [sc["n"].update(tnames(i.optional_vars)) for i in n.items if i.optional_vars]
        elif isinstance(n, ast.ExceptHandler) and n.name: sc["n"].add(n.name)
        elif isinstance(n, (ast.Import, ast.ImportFrom)): [sc["n"].add(a.asname or a.name.split(".")[0]) for a in n.names]
        elif isinstance(n, ast.Delete): [sc["n"].update(tnames(t)) for t in n.targets]
        for c in ast.iter_child_nodes(n): visit(c)
    for s in body: visit(s)
    return sc
def structure(tree):
    sysm, argv, out, err, stdin_names, fi_mods, fi_names = {"sys"}, set(), set(), set(), set(), set(), set()
    amod, actor = set(), set()
    for n in ast.walk(tree):
        if isinstance(n, ast.Import):
            [(sysm if a.name == "sys" else amod if a.name == "argparse" else fi_mods if a.name == "fileinput" else set()).add(a.asname or a.name.split(".")[0]) for a in n.names]
        elif isinstance(n, ast.ImportFrom):
            [(argv if a.name == "argv" else stdin_names if a.name == "stdin" else out if a.name == "stdout" else err if a.name == "stderr" else set()).add(a.asname or a.name) for a in n.names if n.module == "sys"]
            [actor.add(a.asname or a.name) for a in n.names if n.module == "argparse" and a.name == "ArgumentParser"]; [fi_names.add(a.asname or a.name) for a in n.names if n.module == "fileinput"]
    def ctor(x):
        f = x.func if isinstance(x, ast.Call) else None
        return f is not None and ((isinstance(f, ast.Name) and f.id in actor) or (isinstance(f, ast.Attribute) and f.attr == "ArgumentParser" and isinstance(f.value, ast.Name) and f.value.id in amod))
    pv = set()
    def pexpr(x):
        return ctor(x) or (isinstance(x, ast.Name) and x.id in pv) or (isinstance(x, ast.Call) and isinstance(x.func, ast.Attribute) and x.func.attr in PRET and pexpr(x.func.value))
    ch = True
    while ch:
        ch = False
        for n in ast.walk(tree):
            for t, v in ([(t, n.value) for t in n.targets] if isinstance(n, ast.Assign) else ([(n.target, n.value)] if isinstance(n, ast.AnnAssign) and n.value is not None else [])):
                if isinstance(t, ast.Name) and pexpr(v) and t.id not in pv: pv.add(t.id); ch = True
    for n in ast.walk(tree):
        if isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name) and isinstance(n.value, ast.Attribute) and isinstance(n.value.value, ast.Name) and n.value.value.id in sysm:
            (out if n.value.attr == "stdout" else err if n.value.attr == "stderr" else argv if n.value.attr == "argv" else stdin_names if n.value.attr == "stdin" else set()).add(n.targets[0].id)
    return ctor, pexpr, sysm, argv, out, err, pv, stdin_names, fi_mods, fi_names
def analyze(source):
    if "\x00" in source: return False
    tl = low(source)
    if any(m in tl for m in OTHER): return False
    try: tree = ast.parse(source)
    except BaseException: return False
    ctor, pexpr, sysm, argv, out, err, pv, stdin_names, fi_mods, fi_names = structure(tree)
    is_err = lambda x: (isinstance(x, ast.Name) and x.id in err) or (isinstance(x, ast.Attribute) and x.attr == "stderr" and isinstance(x.value, ast.Name) and x.value.id in sysm)
    is_argv = lambda x: (isinstance(x, ast.Name) and x.id in argv) or (isinstance(x, ast.Attribute) and x.attr == "argv" and isinstance(x.value, ast.Name) and x.value.id in sysm)
    is_stdin = lambda x: (isinstance(x, ast.Name) and x.id in stdin_names) or (isinstance(x, ast.Attribute) and x.attr == "stdin" and isinstance(x.value, ast.Name) and x.value.id in sysm)
    lines = source.splitlines(keepends=True)
    starts = [0] + [i + 1 for i, c in enumerate(source) if c == "\n"]
    off = lambda ln, col: starts[ln - 1] + len(lines[ln - 1].encode("utf-8")[:col].decode("utf-8", "replace"))
    span = lambda n: (off(n.lineno, n.col_offset), off(n.end_lineno, n.end_col_offset))
    ranges = []
    for n in ast.walk(tree):
        if isinstance(n, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)) and n.body:
            f = n.body[0]
            if isinstance(f, ast.Expr) and isinstance(f.value, ast.Constant) and isinstance(f.value.value, str): ranges.append(span(f.value))
        if isinstance(n, ast.Call):
            keys = KEYS if ctor(n) or (isinstance(n.func, ast.Attribute) and n.func.attr in ("add_argument", "add_parser") and pexpr(n.func.value)) else set()
            ranges.extend(span(kw.value) for kw in n.keywords if kw.arg in keys)
    try:
        for tok in tokenize.generate_tokens(io.StringIO(source).readline):
            if tok.type == tokenize.COMMENT:
                (sr, sc), (er, ec) = tok.start, tok.end
                ranges.append((starts[sr - 1] + sc, starts[er - 1] + ec))
    except BaseException: return False
    pos, found = 0, False
    while True:
        idx = tl.find(M, pos)
        if idx < 0: break
        found = True
        if not any(a <= idx and idx + len(M) <= b for a, b in ranges): return False
        pos = idx + 1
    if not found: return False
    mod = scope_for(tree.body)
    scopes = {}
    def fscope(fn):
        k = id(fn)
        if k not in scopes:
            ps = [a.arg for a in list(fn.args.posonlyargs) + list(fn.args.args) + list(fn.args.kwonlyargs)]
            if fn.args.vararg: ps.append(fn.args.vararg.arg)
            if fn.args.kwarg: ps.append(fn.args.kwarg.arg)
            scopes[k] = scope_for(fn.body, mod, ps)
        return scopes[k]
    def fixed(x, sc, st=()):
        if x is None or isinstance(x, ast.Constant): return True
        if isinstance(x, ast.Name):
            if x.id == "__doc__": return True
            if x.id in st: return False
            cur = sc
            while cur:
                if x.id in cur["n"]: return False
                if x.id in cur["a"]: return all(fixed(v, cur, st + (x.id,)) for v in cur["a"][x.id])
                cur = cur["p"]
            return False
        if isinstance(x, ast.Attribute): return x.attr == "__doc__" or (x.attr == "description" and pexpr(x.value))
        if isinstance(x, ast.Subscript): return (isinstance(x.slice, ast.Constant) and x.slice.value == 0) if is_argv(x.value) else fixed(x.value, sc, st) and fixed(x.slice, sc, st)
        if isinstance(x, ast.Call):
            if isinstance(x.func, ast.Name) and x.func.id == "len" and len(x.args) == 1 and not x.keywords and is_argv(x.args[0]): return True
            return isinstance(x.func, ast.Attribute) and x.func.attr in ("format_help", "format_usage") and pexpr(x.func.value)
        if isinstance(x, ast.JoinedStr): return all(fixed(v, sc, st) for v in x.values)
        if isinstance(x, ast.FormattedValue): return fixed(x.value, sc, st) and (x.format_spec is None or fixed(x.format_spec, sc, st))
        if isinstance(x, (ast.UnaryOp, ast.Starred)): return fixed(x.operand if isinstance(x, ast.UnaryOp) else x.value, sc, st)
        if isinstance(x, (ast.BinOp, ast.BoolOp, ast.Compare, ast.IfExp)):
            kids = [x.left, x.right] if isinstance(x, ast.BinOp) else list(x.values) if isinstance(x, ast.BoolOp) else [x.left] + list(x.comparators) if isinstance(x, ast.Compare) else [x.test, x.body, x.orelse]
            return all(fixed(v, sc, st) for v in kids)
        if isinstance(x, (ast.Tuple, ast.List, ast.Set)): return all(fixed(e, sc, st) for e in x.elts)
        if isinstance(x, ast.Dict): return all(k is not None and fixed(k, sc, st) and fixed(v, sc, st) for k, v in zip(x.keys, x.values))
        if isinstance(x, ast.Slice): return all(fixed(v, sc, st) for v in (x.lower, x.upper, x.step))
        return False
    funcs = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
    st = {"out": False, "bad": False, "input": False, "reach": set(), "done": set()}
    def notimpl(x):
        while isinstance(x, ast.Call): x = x.func
        return (isinstance(x, ast.Name) and x.id == "NotImplementedError") or (isinstance(x, ast.Attribute) and x.attr == "NotImplementedError")
    def open_reads(c):
        index = 0 if isinstance(c.func, ast.Attribute) else 1
        mode = c.args[index] if len(c.args) > index else next((kw.value for kw in c.keywords if kw.arg == "mode"), None)
        return mode is None or (isinstance(mode, ast.Constant) and isinstance(mode.value, str) and ("r" in mode.value or "+" in mode.value))
    def expr(n, sc):
        if n is None or isinstance(n, (ast.Lambda, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)): return
        if isinstance(n, ast.Call):
            if isinstance(n.func, ast.Name):
                if n.func.id == "print":
                    fk = next((kw.value for kw in n.keywords if kw.arg == "file"), None)
                    if (fk is None or not is_err(fk)) and any(not fixed(a, sc) for a in list(n.args) + [kw.value for kw in n.keywords if kw.arg != "file"]): st["out"] = True
                elif n.func.id in funcs: st["reach"].add(n.func.id)
                if n.func.id == "input" or n.func.id in fi_names or (n.func.id == "open" and open_reads(n)): st["input"] = True
            elif isinstance(n.func, ast.Attribute):
                if n.func.attr == "write" and not is_err(n.func.value) and any(not fixed(a, sc) for a in list(n.args) + [kw.value for kw in n.keywords]): st["out"] = True
                if n.func.attr in ("parse_args", "parse_known_args", "read_text") or (n.func.attr == "open" and open_reads(n)) or (isinstance(n.func.value, ast.Name) and n.func.value.id in fi_mods): st["input"] = True
            if isinstance(n.func, ast.Name) and n.func.id == "len" and len(n.args) == 1 and not n.keywords and is_argv(n.args[0]): return
        if isinstance(n, ast.Subscript) and is_argv(n.value) and isinstance(n.slice, ast.Constant) and n.slice.value == 0: return
        if is_argv(n) or is_stdin(n): st["input"] = True
        for c in ast.iter_child_nodes(n): expr(c, sc)
    def truth(x):
        if isinstance(x, ast.Constant): return bool(x.value)
        if isinstance(x, ast.UnaryOp) and isinstance(x.op, ast.Not):
            v = truth(x.operand); return None if v is None else not v
        if isinstance(x, ast.Compare) and len(x.ops) == 1 and isinstance(x.ops[0], (ast.Eq, ast.NotEq)):
            g = lambda e: e.value if isinstance(e, ast.Constant) and isinstance(e.value, str) else ("__main__" if isinstance(e, ast.Name) and e.id == "__name__" else None)
            l, r = g(x.left), g(x.comparators[0])
            return None if l is None or r is None else (l == r if isinstance(x.ops[0], ast.Eq) else l != r)
        return None
    def block(ss, sc):
        for s in ss:
            if isinstance(s, ast.Return): expr(s.value, sc); return False
            if isinstance(s, ast.Raise):
                if notimpl(s.exc): st["bad"] = True
                expr(s.exc, sc); expr(s.cause, sc); return False
            if not stmt(s, sc): return False
        return True
    def stmt(s, sc):
        if isinstance(s, ast.If):
            expr(s.test, sc); v = truth(s.test)
            if v is True: return block(s.body, sc)
            if v is False: return block(s.orelse, sc)
            b1 = block(s.body, sc); b2 = block(s.orelse, sc); return b1 or b2
        if isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)): return True
        if isinstance(s, (ast.For, ast.AsyncFor)): expr(s.iter, sc); block(s.body, sc); block(s.orelse, sc); return True
        if isinstance(s, ast.While):
            expr(s.test, sc)
            if truth(s.test) is False: return block(s.orelse, sc)
            block(s.body, sc); block(s.orelse, sc); return True
        if isinstance(s, (ast.With, ast.AsyncWith)):
            [expr(it.context_expr, sc) for it in s.items]; return block(s.body, sc)
        if type(s).__name__ in ("Try", "TryStar"):
            block(s.body, sc)
            for h in s.handlers: expr(h.type, sc); block(h.body, sc)
            block(s.orelse, sc); block(s.finalbody, sc); return True
        for c in ast.iter_child_nodes(s):
            if isinstance(c, ast.expr): expr(c, sc)
            elif isinstance(c, ast.stmt): stmt(c, sc)
        return True
    block(tree.body, mod)
    while True:
        pend = sorted(st["reach"] - st["done"])
        if not pend: break
        for nm in pend:
            st["done"].add(nm)
            fn = funcs.get(nm)
            if fn is not None: block(fn.body, fscope(fn))
    return st["out"] and st["input"] and not st["bad"]
def main():
    try: sources = json.load(sys.stdin)
    except BaseException: sys.stdout.write("KEEP\n"); return
    if not isinstance(sources, list): sources = [sources]
    for source in sources:
        try: ok = isinstance(source, str) and analyze(source)
        except BaseException: ok = False
        sys.stdout.write("PASS\n" if ok else "KEEP\n")
main()
"#;

const SCAFFOLD_MARKER_WORDS: [&str; 7] = [
    "todo",
    "placeholder",
    "coming soon",
    "hello world",
    "press any key",
    "start screen",
    "title screen",
];

pub(super) fn has_scaffold_marker(lower: &str) -> bool {
    SCAFFOLD_MARKER_WORDS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn has_other_scaffold_marker(lower: &str) -> bool {
    SCAFFOLD_MARKER_WORDS
        .iter()
        .any(|marker| *marker != "hello world" && lower.contains(marker))
}

pub(super) fn hello_world_candidate(file: &super::SourceFile) -> bool {
    let lower_path = file.rel.to_ascii_lowercase();
    if file.content.trim().is_empty()
        || lower_path.ends_with("layout.tsx")
        || lower_path.ends_with("layout.jsx")
        || crate::planner::profiles::nextjs::is_engine_owned_scaffold_page(&file.rel, &file.content)
        || !lower_path.ends_with(".py")
    {
        return false;
    }
    let lower = file.content.to_ascii_lowercase();
    lower.contains("hello world")
        && !has_other_scaffold_marker(&lower)
        && !super::source_file_has_interactive_ui(file)
        && !super::source_file_has_non_static_screen(file)
}

type CacheKey = (PathBuf, [u8; 32]);

enum BatchAnalysis {
    Values(Vec<bool>),
    ContentFailure,
    Unclear,
}

pub(super) fn confirmed_input_processing(source: &str, root: &Path) -> bool {
    let path_var = std::env::var_os("PATH");
    confirmed_with_path(source, root, path_var.as_deref())
}

pub(super) fn prime_workspace(workspace: &mut super::WorkspaceEvidence, root: &Path) {
    let path_var = std::env::var_os("PATH");
    prime_workspace_with(workspace, root, path_var.as_deref(), TIMEOUT);
}

fn prime_workspace_with(
    workspace: &mut super::WorkspaceEvidence,
    root: &Path,
    path_var: Option<&OsStr>,
    timeout: Duration,
) {
    let (indices, verdicts) = {
        let indices = workspace
            .source_files
            .iter()
            .enumerate()
            .filter(|(_, file)| hello_world_candidate(file))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let sources = indices
            .iter()
            .map(|index| workspace.source_files[*index].content.as_str())
            .collect::<Vec<_>>();
        let verdicts = prime_with_path(&sources, root, path_var, timeout);
        (indices, verdicts)
    };
    for (index, verdict) in indices.iter().zip(verdicts) {
        workspace.source_files[*index].python_input_processing = Some(verdict.unwrap_or(false));
    }
}

pub(super) fn prime_files(files: &mut [(String, super::SourceFile)], root: &Path) {
    let path_var = std::env::var_os("PATH");
    prime_files_with(files, root, path_var.as_deref(), TIMEOUT);
}

fn prime_files_with(
    files: &mut [(String, super::SourceFile)],
    root: &Path,
    path_var: Option<&OsStr>,
    timeout: Duration,
) {
    let (indices, verdicts) = {
        let indices = files
            .iter()
            .enumerate()
            .filter(|(_, (_, file))| hello_world_candidate(file))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let sources = indices
            .iter()
            .map(|index| files[*index].1.content.as_str())
            .collect::<Vec<_>>();
        let verdicts = prime_with_path(&sources, root, path_var, timeout);
        (indices, verdicts)
    };
    for (index, verdict) in indices.iter().zip(verdicts) {
        files[*index].1.python_input_processing = Some(verdict.unwrap_or(false));
    }
}

pub(super) fn fallback_implementation(
    root: &Path,
    path: &str,
    workspace: &super::WorkspaceEvidence,
) -> bool {
    let mut file = super::SourceFile::new_with_route_bound_at_root(
        path.to_string(),
        std::fs::read_to_string(root.join(path)).unwrap_or_default(),
        true,
        root,
    );
    file.python_input_processing = Some(
        workspace
            .source_files
            .iter()
            .find(|source| source.rel == path)
            .and_then(|source| source.python_input_processing)
            .unwrap_or(false),
    );
    super::artifact_role_for_file(&file).satisfies_implementation()
}

fn cache_get(key: &CacheKey) -> Option<bool> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .copied()
}

fn confirmed_with_path(source: &str, root: &Path, path_var: Option<&OsStr>) -> bool {
    if source.len() > MAX_SOURCE_BYTES || source.as_bytes().contains(&0) {
        return false;
    }
    let entries = safe_path_entries(path_var, root);
    let Some(python) = find_python3_in_entries(&entries, root) else {
        return false;
    };
    let key: CacheKey = (python.clone(), analysis_key(source));
    if let Some(cached) = cache_get(&key) {
        return cached;
    }
    match run_python_batch(&[source], root, &python, &entries, TIMEOUT) {
        BatchAnalysis::Values(values) if values.len() == 1 => {
            let result = values[0];
            cache_store(key, result);
            result
        }
        BatchAnalysis::Values(_) | BatchAnalysis::ContentFailure | BatchAnalysis::Unclear => false,
    }
}

fn prime_with_path(
    sources: &[&str],
    root: &Path,
    path_var: Option<&OsStr>,
    timeout: Duration,
) -> Vec<Option<bool>> {
    let mut verdicts = vec![None; sources.len()];
    if sources.is_empty() {
        return verdicts;
    }
    let entries = safe_path_entries(path_var, root);
    let Some(python) = find_python3_in_entries(&entries, root) else {
        return verdicts;
    };
    let mut seen: HashMap<CacheKey, usize> = HashMap::new();
    let mut pending: Vec<(CacheKey, &str, Vec<usize>)> = Vec::new();
    for (index, &source) in sources.iter().enumerate() {
        if source.len() > MAX_SOURCE_BYTES || source.as_bytes().contains(&0) {
            continue;
        }
        let key: CacheKey = (python.clone(), analysis_key(source));
        if let Some(cached) = cache_get(&key) {
            verdicts[index] = Some(cached);
            continue;
        }
        if let Some(&slot) = seen.get(&key) {
            pending[slot].2.push(index);
        } else {
            seen.insert(key.clone(), pending.len());
            pending.push((key, source, vec![index]));
        }
    }
    let mut start = 0;
    while start < pending.len() {
        let mut end = start;
        let mut bytes = 0;
        while end < pending.len()
            && end - start < MAX_BATCH_SOURCES
            && (end == start || bytes + pending[end].1.len() <= MAX_BATCH_BYTES)
        {
            bytes += pending[end].1.len();
            end += 1;
        }
        let chunk = &pending[start..end];
        let chunk_sources: Vec<&str> = chunk.iter().map(|(_, source, _)| *source).collect();
        match run_python_batch(&chunk_sources, root, &python, &entries, timeout) {
            BatchAnalysis::Values(values) if values.len() == chunk.len() => {
                for ((key, _, indices), value) in chunk.iter().zip(values) {
                    cache_store(key.clone(), value);
                    for &index in indices {
                        verdicts[index] = Some(value);
                    }
                }
            }
            BatchAnalysis::Unclear => {}
            BatchAnalysis::Values(_) | BatchAnalysis::ContentFailure => {
                for (key, source, indices) in chunk {
                    if let BatchAnalysis::Values(values) =
                        run_python_batch(&[*source], root, &python, &entries, timeout)
                        && values.len() == 1
                    {
                        let value = values[0];
                        cache_store(key.clone(), value);
                        for &index in indices {
                            verdicts[index] = Some(value);
                        }
                    }
                }
            }
        }
        start = end;
    }
    verdicts
}

fn analysis_key(source: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.finalize().into()
}

fn cache() -> &'static Mutex<HashMap<CacheKey, bool>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_store(key: CacheKey, value: bool) {
    let mut cache = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.insert(key, value);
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
        return Some(candidate);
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

fn run_python_batch(
    sources: &[&str],
    root: &Path,
    python: &Path,
    path_entries: &[PathBuf],
    timeout: Duration,
) -> BatchAnalysis {
    if sources.is_empty() {
        return BatchAnalysis::Values(Vec::new());
    }
    let payload = match serde_json::to_vec(sources) {
        Ok(payload) => payload,
        Err(_) => return BatchAnalysis::Unclear,
    };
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
        Err(_) => return BatchAnalysis::Unclear,
    };
    let mut stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = child.kill();
            return BatchAnalysis::Unclear;
        }
    };
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&payload);
        let _ = stdin.flush();
    });
    let options = BoundedProcessOptions {
        stream_limit_bytes: (sources.len() * 6 + 64).max(64),
        ..BoundedProcessOptions::default()
    };
    let output =
        bounded_process::wait_with_timeout_and_options(child, timeout, || false, || false, options);
    let _ = writer.join();
    let Ok(output) = output else {
        return BatchAnalysis::Unclear;
    };
    if output.kind != BoundedProcessOutcomeKind::Exited {
        return BatchAnalysis::Unclear;
    }
    if !output.status.is_some_and(|status| status.success()) {
        return BatchAnalysis::Unclear;
    }
    if output.stdout_dropped_bytes != 0
        || output.stderr_dropped_bytes != 0
        || !output.stderr.is_empty()
        || !output.stdout.ends_with(b"\n")
    {
        return BatchAnalysis::ContentFailure;
    }
    let Ok(text) = std::str::from_utf8(&output.stdout) else {
        return BatchAnalysis::ContentFailure;
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() != sources.len() {
        return BatchAnalysis::ContentFailure;
    }
    let mut values = Vec::with_capacity(lines.len());
    for line in lines {
        match line {
            "PASS" => values.push(true),
            "KEEP" => values.push(false),
            _ => return BatchAnalysis::ContentFailure,
        }
    }
    BatchAnalysis::Values(values)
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

    fn hanging_python_fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/issue1542-docstring-scaffold-phrase/fixtures/hanging_python3.sh",
        )
    }

    const WORKING_SOURCE: &str =
        "\"\"\"hello world\"\"\"\nimport sys\nprint(sys.argv[1].upper())\n";

    #[test]
    fn python3_inside_work_folder_is_never_run() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        symlink(fake_python_fixture(), bin.join("python3")).unwrap();
        let sentinel = bin.join("python3_ran");
        let fake_only = std::env::join_paths([&bin]).unwrap();
        assert!(!confirmed_with_path(
            WORKING_SOURCE,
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
        assert!(confirmed_with_path(
            WORKING_SOURCE,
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

    #[test]
    fn python_timeout_does_not_grow_launches_with_files() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(hanging_python_fixture(), outside.path().join("python3")).unwrap();
        let path = std::env::join_paths([outside.path()]).unwrap();
        let mut workspace = super::super::WorkspaceEvidence::default();
        let mut required = Vec::new();
        for index in 0..6 {
            let rel = format!("case{index}/cli.py");
            let full = root.path().join(&rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, WORKING_SOURCE).unwrap();
            let file = super::super::SourceFile::new_with_route_bound_at_root(
                rel.clone(),
                WORKING_SOURCE.to_string(),
                true,
                root.path(),
            );
            workspace.source_files.push(file);
            required.push(rel);
        }
        prime_workspace_with(
            &mut workspace,
            root.path(),
            Some(path.as_os_str()),
            Duration::from_millis(500),
        );
        let launches = || {
            std::fs::read_to_string(outside.path().join("launches"))
                .unwrap_or_default()
                .lines()
                .count()
        };
        assert_eq!(launches(), 1);
        assert!(
            workspace
                .source_files
                .iter()
                .all(|file| file.python_input_processing == Some(false))
        );
        assert!(!super::super::has_implementation_artifact(
            root.path(),
            &required,
            &workspace,
        ));
        assert_eq!(launches(), 1);
    }
}
