//! Issue #1635: the files a changed implementation names, and the files that
//! name it. An application split over several files is judged as one when the
//! run changes a part of it.
//!
//! A reference is a name that can only mean a file or a module: the file name
//! with its extension, the last part of a quoted path, or a word of a line that
//! names modules. A bare word of ordinary code is not one, so a variable called
//! `index` does not join `index.html`. A file that is imported as its folder
//! also goes by the folder's name, and the files of one folder are joined
//! where the language lets them use each other without an import.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// A larger file is not read for references, which joins less.
const MAX_BYTES: u64 = 1024 * 1024;
/// A line starting with one of these words names modules.
const LINE_STARTS: &[&str] = &["import", "from", "use", "mod", "include", "using"];
/// A line holding one of these words names modules.
const CALLS: &[&str] = &[
    "require",
    "require_relative",
    "require_once",
    "include_once",
];

/// Files imported by the name of the folder that holds them.
const FOLDER_FILES: &[(&str, Option<&str>)] = &[
    ("index", None),
    ("__init__", Some("py")),
    ("mod", Some("rs")),
];
/// Extensions whose files in one folder use each other without an import.
const FOLDER_SCOPED: &[&str] = &["kt", "swift"];

/// How a name was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Form {
    /// A file name or a path: any file it names.
    Path,
    /// A bare module name: a file of the same extension.
    Module,
}

/// Every file of `candidates` joined to one of `seeds` by name, in either
/// direction and over any number of steps, together with the seeds.
pub(super) fn connected(
    root: &Path,
    seeds: &BTreeSet<String>,
    candidates: &BTreeSet<String>,
) -> BTreeSet<String> {
    if seeds.is_empty() {
        return BTreeSet::new();
    }
    // The files each name means.
    let mut named: HashMap<&str, Vec<&str>> = HashMap::new();
    for path in candidates {
        for key in names(path) {
            named.entry(key).or_default().push(path);
        }
    }
    // What each file refers to, and who refers to each name. A module name is
    // kept with the extension of the file that wrote it.
    let mut refers: BTreeMap<&str, Vec<Reference>> = BTreeMap::new();
    let mut referrers: BTreeMap<Reference, Vec<&str>> = BTreeMap::new();
    for path in candidates {
        let Some(text) = read(root, path) else {
            continue;
        };
        for (word, form) in references(&text, |word| named.contains_key(word)) {
            let Some((&word, _)) = named.get_key_value(word) else {
                continue;
            };
            let reference = (word, (form == Form::Module).then(|| extension(path)));
            refers.entry(path).or_default().push(reference);
            referrers.entry(reference).or_default().push(path);
        }
    }
    let mut folders: BTreeMap<(&Path, &str), Vec<&str>> = BTreeMap::new();
    for path in candidates {
        if FOLDER_SCOPED.contains(&extension(path)) {
            folders.entry(folder(path)).or_default().push(path);
        }
    }
    // Each name and folder is followed once in each direction, so the walk
    // stays linear when many files share one.
    let mut joined = seeds.clone();
    let mut pending = seeds.iter().map(String::as_str).collect::<Vec<_>>();
    let mut followed = BTreeSet::new();
    while let Some(path) = pending.pop() {
        let mut next = Vec::new();
        for reference @ (word, kind) in refers.remove(path).unwrap_or_default() {
            if followed.insert(reference) {
                let targets = named.get(word).into_iter().flatten();
                next.extend(targets.filter(|it| kind.is_none_or(|kind| extension(it) == kind)));
            }
        }
        next.extend(folders.remove(&folder(path)).unwrap_or_default());
        for word in names(path) {
            for kind in [None, Some(extension(path))] {
                next.extend(referrers.remove(&(word, kind)).unwrap_or_default());
            }
        }
        for path in next {
            if joined.insert(path.to_string()) {
                pending.push(path);
            }
        }
    }
    joined
}

/// A name, and for a bare module name the extension it stays within.
type Reference<'a> = (&'a str, Option<&'a str>);

/// The names `path` goes by: its file name, the name without its extension
/// and, for a file imported as its folder, the folder's name.
fn names(path: &str) -> impl Iterator<Item = &str> {
    let file = Path::new(path);
    let name = file.file_name().and_then(|name| name.to_str());
    let stem = file.file_stem().and_then(|stem| stem.to_str());
    let as_folder = FOLDER_FILES.iter().any(|(folder_file, only)| {
        stem == Some(*folder_file) && only.is_none_or(|only| extension(path) == only)
    });
    let parent = file.parent().and_then(Path::file_name);
    name.into_iter()
        .chain(stem.filter(|stem| name != Some(stem)))
        .chain(parent.and_then(|it| it.to_str()).filter(|_| as_folder))
}

fn folder(path: &str) -> (&Path, &str) {
    let parent = Path::new(path).parent().unwrap_or(Path::new(""));
    (parent, extension(path))
}

fn extension(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
}

fn read(root: &Path, path: &str) -> Option<String> {
    let path = root.join(path);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// The references of `text` to a name that some file has.
fn references<'a>(text: &'a str, known: impl Fn(&str) -> bool) -> BTreeSet<(&'a str, Form)> {
    let mut found = BTreeSet::new();
    let mut add = |name: &'a str, form: Form| {
        if known(name) {
            found.insert((name, form));
        }
    };
    let word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-';
    for line in text.lines() {
        // `store.py`, `app.js`, wherever it stands.
        for token in line.split(|ch: char| !word(ch) && ch != '.') {
            let token = token.trim_matches('.');
            if token.contains('.') {
                add(token, Form::Path);
            }
        }
        // `"./TodoForm"`, `"components/TodoForm"`.
        for quote in ['"', '\'', '`'] {
            for quoted in line.split(quote).skip(1).step_by(2) {
                let Some((_, last)) = quoted.rsplit_once('/') else {
                    continue;
                };
                add(last, Form::Path);
                if let Some((stem, _)) = last.rsplit_once('.') {
                    add(stem, Form::Path);
                }
            }
        }
        // `import store`, `from store import add`, `require("store")`.
        let words = || line.split(|ch: char| !word(ch)).filter(|it| !it.is_empty());
        if words()
            .next()
            .is_some_and(|first| LINE_STARTS.contains(&first))
            || words().any(|it| CALLS.contains(&it))
        {
            words().for_each(|it| add(it, Form::Module));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(files: &[(&str, &str)], seed: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let candidates = files.iter().map(|(path, _)| path.to_string()).collect();
        connected(dir.path(), &BTreeSet::from([seed.to_string()]), &candidates)
            .into_iter()
            .collect()
    }

    #[test]
    fn files_that_name_each_other_are_joined_from_either_side() {
        let react: &[(&str, &str)] = &[
            (
                "src/app/page.tsx",
                "import TodoForm from \"../components/TodoForm\";\n",
            ),
            ("src/components/TodoForm.tsx", "export default 1;\n"),
        ];
        let html: &[(&str, &str)] = &[
            ("index.html", "<script src=app.js></script>\n"),
            ("app.js", "const items = [];\n"),
        ];
        let python: &[(&str, &str)] = &[
            ("main.py", "import sys, store\n"),
            ("store.py", "items = []\n"),
        ];
        let lua: &[(&str, &str)] = &[
            ("main.lua", "local store = require(\"store\")\n"),
            ("store.lua", "return {}\n"),
        ];
        let folder_index: &[(&str, &str)] = &[
            (
                "src/App.jsx",
                "import TodoList from \"./components/TodoList\";\n",
            ),
            ("src/components/TodoList/index.tsx", "export default 1;\n"),
        ];
        let package: &[(&str, &str)] = &[
            ("app/__init__.py", "\n"),
            ("app/store.py", "items = []\n"),
            ("main.py", "from app import store\n"),
        ];
        let relative: &[(&str, &str)] = &[
            ("app/__init__.py", "from . import cli\n"),
            ("app/cli.py", "from . import store\n"),
            ("app/store.py", "items = []\n"),
        ];
        let initial: &[(&str, &str)] = &[
            ("main.py", "import store\n"),
            ("store/__init__.py", "items = []\n"),
        ];
        let module: &[(&str, &str)] = &[
            ("src/main.rs", "mod store;\n"),
            ("src/store/mod.rs", "pub struct Store;\n"),
        ];
        let kotlin: &[(&str, &str)] = &[
            ("app/Main.kt", "fun main() { Store() }\n"),
            ("app/Store.kt", "class Store\n"),
        ];
        let swift: &[(&str, &str)] = &[
            ("Store.swift", "class Store {}\n"),
            ("main.swift", "let store = Store()\n"),
        ];
        for files in [
            react,
            html,
            python,
            lua,
            folder_index,
            package,
            relative,
            initial,
            module,
            kotlin,
            swift,
        ] {
            let mut all = files
                .iter()
                .map(|(path, _)| path.to_string())
                .collect::<Vec<_>>();
            all.sort();
            for (seed, _) in files {
                assert_eq!(joined(files, seed), all, "{seed}");
            }
        }
    }

    #[test]
    fn a_chain_is_followed_to_its_end() {
        let files = [
            ("index.html", "<script src=\"app.js\"></script>\n"),
            ("app.js", "import { add } from \"./lib/store\";\n"),
            ("lib/store.js", "export function add() {}\n"),
        ];
        assert_eq!(joined(&files, "lib/store.js").len(), 3);
    }

    #[test]
    fn a_folder_joins_only_its_own_files_of_a_scoped_language() {
        let files = [
            ("app/Store.kt", "class Store\n"),
            ("app/notes.py", "print(1)\n"),
            ("app/tool.py", "print(2)\n"),
            ("other/Tool.kt", "fun main() {}\n"),
        ];
        assert_eq!(joined(&files, "app/Store.kt"), ["app/Store.kt"]);
        assert_eq!(joined(&files, "app/tool.py"), ["app/tool.py"]);
    }

    #[test]
    fn ordinary_words_join_nothing() {
        let files = [
            ("index.html", "<form><input></form>\n"),
            (
                "src/Counter.jsx",
                "export default function Counter() { return 1; }\n",
            ),
            (
                "tool.py",
                "from collections import Counter\nfor index, item in enumerate([]):\n    print(index)\n",
            ),
        ];
        assert_eq!(joined(&files, "tool.py"), ["tool.py"]);
    }
}
