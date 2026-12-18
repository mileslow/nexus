//! Go to Definition without a language server: finds where a name is
//! defined by how definitions are written in the common languages
//! (`fn name`, `class Name`, `def name`, `const name =`, `func (r T) name`
//! and so on), first in the file it was asked from, then across the
//! folder's other files in the same language.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use regex::Regex;

use crate::file_search::Indexed;

/// Bigger files are data more often than code.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Where a name is defined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    pub path: PathBuf,
    /// Counted from 0.
    pub line: usize,
    /// Byte range of the name in the line.
    pub range: std::ops::Range<usize>,
}

/// Whether `name` could be a name a definition gives: a word of letters,
/// digits and underscores (and `$`, for JavaScript) not starting with a
/// digit.
pub fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// The name around byte `offset` of `line`, and where it is.
pub fn name_at(line: &str, offset: usize) -> Option<(std::ops::Range<usize>, &str)> {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let offset = offset.min(line.len());
    if !line.is_char_boundary(offset) {
        return None;
    }
    let start = line[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| part(c))
        .last()
        .map_or(offset, |(at, _)| at);
    let end = offset
        + line[offset..]
            .char_indices()
            .find(|&(_, c)| !part(c))
            .map_or(line.len() - offset, |(at, _)| at);
    let name = &line[start..end];
    is_name(name).then_some((start..end, name))
}

/// How sure a pattern is that a line defines the name: lower is surer.
/// Types and functions come before variables, which may be local.
struct Patterns {
    strong: Regex,
    weak: Regex,
}

impl Patterns {
    fn new(name: &str) -> Option<Self> {
        let name = regex::escape(name);
        // Words that may come before what is being defined.
        let modifiers = r#"(?:(?:pub(?:\([^)]*\))?|export|default|declare|async|unsafe|extern(?:\s+"[^"]*")?|public|private|protected|internal|static|abstract|final|sealed|open|override|virtual|inline|data|readonly|partial|fileprivate|lazy|suspend|operator|infix|tailrec|external)\s+)*"#;
        let kinds = r"(?:fn|struct|enum|trait|type|union|mod|macro_rules!|class|interface|def|defp|defmodule|defmacro|defstruct|func|fun|function\*?|module|namespace|object|record|protocol|typealias|extension|#define)";
        // `func (r *T) name` in Go.
        let receiver = r"(?:\([^)]*\)\s*)?";
        let strong = format!(
            r"^[ \t]*{modifiers}{kinds}\s+{receiver}(?:\*\s*)?(?P<name>{name})\b"
        );
        let weak = [
            // Constants and variables.
            format!(r"^[ \t]*{modifiers}(?:const|static|let|var|val|lateinit\s+var)\s+(?:mut\s+)?(?P<n1>{name})\b"),
            // A name given a value at the left edge, as in Python or a shell.
            format!(r"^(?P<n2>{name})\s*(?::[^=]*)?=[^=]"),
            // A shell function, or a method written by its name and
            // arguments, as in a JavaScript class.
            format!(r"^[ \t]*(?:function\s+)?(?:async\s+)?(?:static\s+)?(?:get\s+|set\s+)?(?P<n3>{name})\s*\([^)]*\)\s*(?::[^{{]*)?\{{"),
        ]
        .join("|");
        Some(Patterns {
            strong: Regex::new(&strong).ok()?,
            weak: Regex::new(&format!("(?:{weak})")).ok()?,
        })
    }

    /// How surely `line` defines the name, and where the name is in it.
    fn rank(&self, line: &str) -> Option<(u8, std::ops::Range<usize>)> {
        if let Some(found) = self.strong.captures(line) {
            return Some((0, found.name("name")?.range()));
        }
        let found = self.weak.captures_iter(line).next()?;
        let name = found.iter().skip(1).flatten().next()?;
        Some((1, name.range()))
    }
}

/// Words that start a statement rather than name something; a method
/// pattern would take `if (x) {` for a definition of `if`.
const KEYWORDS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "match", "return", "else", "do", "try", "with",
    "elif", "until", "unless", "foreach", "loop", "new", "await", "yield", "typeof", "sizeof",
];

/// The definitions of `name` in `text`, surest first, then in order.
pub fn definitions_in(text: &str, name: &str) -> Vec<(u8, usize, std::ops::Range<usize>)> {
    if !is_name(name) || KEYWORDS.contains(&name) {
        return Vec::new();
    }
    let Some(patterns) = Patterns::new(name) else {
        return Vec::new();
    };
    let mut found: Vec<(u8, usize, std::ops::Range<usize>)> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(name))
        .filter_map(|(index, line)| {
            let (rank, range) = patterns.rank(line)?;
            Some((rank, index, range))
        })
        .collect();
    found.sort_by_key(|(rank, line, _)| (*rank, *line));
    found
}

/// The family of languages a file is in, so a name used in TypeScript is
/// not looked for in Python. Files outside a known family go with others
/// of the same extension.
fn family(path: &Path) -> String {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let family = match extension.as_str() {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte" | "astro" => {
            "js"
        }
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "m" | "mm" => "c",
        "py" | "pyi" => "py",
        "kt" | "kts" | "java" => "jvm",
        "sh" | "bash" | "zsh" => "sh",
        "ex" | "exs" => "ex",
        other => other,
    };
    family.to_string()
}

/// How alike two paths are: how many folders they share from the top.
fn closeness(a: &Path, b: &Path) -> usize {
    a.components()
        .zip(b.components())
        .take_while(|(a, b)| a == b)
        .count()
}

/// Where `name`, used at byte `at` of line `from` of the file at `path`
/// whose text is `text`, is defined: in that file if it is defined there
/// (nearest above the use, for names defined more than once), or else in
/// the other `files` of its language, surest and nearest first. `None`
/// when the use is the definition itself. Blocking; reads the files.
/// `cancel` stops it early.
pub fn find(
    name: &str,
    path: &Path,
    text: &str,
    (from, at): (usize, usize),
    files: &[Indexed],
    cancel: &AtomicBool,
) -> Option<Definition> {
    let all = definitions_in(text, name);
    if all
        .iter()
        .any(|(_, line, range)| *line == from && range.start <= at && at <= range.end)
    {
        return None;
    }
    let here: Vec<_> = all
        .into_iter()
        .filter(|(_, line, _)| *line != from)
        .collect();
    if let Some(best) = here.iter().map(|(rank, _, _)| *rank).min() {
        let surest = here.iter().filter(|(rank, _, _)| *rank == best);
        // The nearest above the use, or else the first.
        let (_, line, range) = surest
            .clone()
            .filter(|(_, line, _)| *line < from)
            .max_by_key(|(_, line, _)| *line)
            .or_else(|| surest.clone().next())?
            .clone();
        return Some(Definition {
            path: path.to_path_buf(),
            line,
            range,
        });
    }

    let wanted = family(path);
    let candidates: Vec<&Indexed> = files
        .iter()
        .filter(|file| file.path != path && family(&file.path) == wanted)
        .collect();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let chunk = candidates.len().div_ceil(workers).max(1);
    let found: Vec<(u8, Definition)> = std::thread::scope(|scope| {
        let handles: Vec<_> = candidates
            .chunks(chunk)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut found = Vec::new();
                    for file in chunk {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let small = std::fs::metadata(&file.path)
                            .is_ok_and(|meta| meta.len() <= MAX_FILE_BYTES);
                        let Some(bytes) = small.then(|| std::fs::read(&file.path).ok()).flatten()
                        else {
                            continue;
                        };
                        // Most files never mention the name.
                        if !bytes.windows(name.len()).any(|window| window == name.as_bytes()) {
                            continue;
                        }
                        let Ok(text) = std::str::from_utf8(&bytes) else {
                            continue;
                        };
                        if let Some((rank, line, range)) =
                            definitions_in(text, name).into_iter().next()
                        {
                            found.push((
                                rank,
                                Definition {
                                    path: file.path.clone(),
                                    line,
                                    range,
                                },
                            ));
                        }
                    }
                    found
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    });
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    found
        .into_iter()
        .min_by_key(|(rank, definition)| {
            (
                *rank,
                std::cmp::Reverse(closeness(&definition.path, path)),
                definition.path.as_os_str().len(),
            )
        })
        .map(|(_, definition)| definition)
}

/// Extensions an import may leave off, in the order they are tried.
const IMPORT_EXTENSIONS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "d.ts", "json", "vue", "svelte", "css",
    "scss", "py", "rs", "go",
];

/// The text between the quotes around byte `offset` of `line`, and where
/// it is.
pub fn quoted_at(line: &str, offset: usize) -> Option<(std::ops::Range<usize>, &str)> {
    if offset > line.len() || !line.is_char_boundary(offset) {
        return None;
    }
    ['"', '\'', '`'].into_iter().find_map(|quote| {
        let open = line[..offset].rfind(quote)?;
        // An even number before it, so it opens a string.
        if line[..open].matches(quote).count() % 2 != 0 {
            return None;
        }
        let close = offset + line[offset..].find(quote)?;
        let inner = open + 1..close;
        (!inner.is_empty()).then(|| (inner.clone(), &line[inner]))
    })
}

/// The file an import names by a path without its extension, as in
/// `from './util'` or `import Card from "@/components/card"`: relative to
/// `folder`, or after `@/` or `~/` to the package the file is in (or its
/// `src`). A folder stands for its `index` file.
pub fn import_target(
    spec: &str,
    folder: &Path,
    probe: &dyn Fn(&Path) -> Option<bool>,
) -> Option<PathBuf> {
    let is_file = |path: &Path| probe(path) == Some(false);
    let bases: Vec<PathBuf> = if spec.starts_with("./") || spec.starts_with("../") {
        vec![folder.join(spec)]
    } else if let Some(rest) = spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
        let package = folder.ancestors().find(|dir| {
            is_file(&dir.join("package.json")) || is_file(&dir.join("tsconfig.json"))
        })?;
        vec![package.join("src").join(rest), package.join(rest)]
    } else {
        return None;
    };
    for base in bases {
        let base = crate::links::normalize(&base);
        if is_file(&base) {
            return Some(base);
        }
        let named = base.file_name()?.to_string_lossy().into_owned();
        for extension in IMPORT_EXTENSIONS {
            let file = base.with_file_name(format!("{named}.{extension}"));
            if is_file(&file) {
                return Some(file);
            }
        }
        if probe(&base) == Some(true) {
            let index = ["index.ts", "index.tsx", "index.js", "index.jsx", "index.mjs", "__init__.py"]
                .iter()
                .map(|name| base.join(name))
                .find(|index| is_file(index));
            if index.is_some() {
                return index;
            }
        }
    }
    None
}

/// The file a Rust `mod name;` line at `path` brings in, and where the
/// name is in the line.
pub fn rust_module(
    line: &str,
    path: &Path,
    probe: &dyn Fn(&Path) -> Option<bool>,
) -> Option<(std::ops::Range<usize>, PathBuf)> {
    if path.extension().is_none_or(|extension| extension != "rs") {
        return None;
    }
    static MODULE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let module = MODULE.get_or_init(|| {
        Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;").expect("pattern")
    });
    let name = module.captures(line)?.get(1)?;
    let folder = path.parent()?;
    let stem = path.file_stem()?.to_string_lossy();
    // `mod.rs`, `lib.rs` and `main.rs` hold their modules beside them;
    // any other file, in a folder of its own name.
    let dir = if matches!(stem.as_ref(), "mod" | "lib" | "main") {
        folder.to_path_buf()
    } else {
        folder.join(stem.as_ref())
    };
    [
        dir.join(format!("{}.rs", name.as_str())),
        dir.join(name.as_str()).join("mod.rs"),
    ]
    .into_iter()
    .find(|file| probe(file) == Some(false))
    .map(|file| (name.range(), file))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up disk: files, and the folders above them.
    fn disk<'a>(files: &'a [&'a str]) -> impl Fn(&Path) -> Option<bool> + 'a {
        move |path: &Path| {
            let path = path.to_string_lossy();
            if files.iter().any(|file| *file == path) {
                Some(false)
            } else if files.iter().any(|file| file.starts_with(&format!("{path}/"))) {
                Some(true)
            } else {
                None
            }
        }
    }

    #[test]
    fn imports_find_their_files_without_extensions() {
        let files = [
            "/w/app/package.json",
            "/w/app/src/lib/util.ts",
            "/w/app/src/components/card/index.tsx",
            "/w/app/src/pages/home.tsx",
            "/w/app/src/styles.css",
        ];
        let probe = disk(&files);
        let folder = Path::new("/w/app/src/pages");
        let found = |spec: &str| import_target(spec, folder, &probe);
        assert_eq!(found("../lib/util"), Some("/w/app/src/lib/util.ts".into()));
        assert_eq!(found("./home"), Some("/w/app/src/pages/home.tsx".into()));
        assert_eq!(found("../styles.css"), Some("/w/app/src/styles.css".into()));
        assert_eq!(found("@/components/card"), Some("/w/app/src/components/card/index.tsx".into()));
        assert_eq!(found("@/lib/util"), Some("/w/app/src/lib/util.ts".into()));
        assert_eq!(found("react"), None);
        assert_eq!(found("./missing"), None);
    }

    #[test]
    fn the_string_under_the_pointer_is_found_between_its_quotes() {
        let line = r#"import { a } from '../lib/util'; // "x""#;
        assert_eq!(quoted_at(line, 22).map(|(_, text)| text), Some("../lib/util"));
        assert_eq!(quoted_at(line, 5), None);
        assert_eq!(quoted_at(r#"f("a", "b")"#, 8).map(|(_, text)| text), Some("b"));
        // Between two strings is not in either.
        assert_eq!(quoted_at(r#"f("a", "b")"#, 5), None);
    }

    #[test]
    fn a_rust_mod_line_opens_its_file() {
        let files = ["/w/src/main.rs", "/w/src/agent/mod.rs", "/w/src/agent/view.rs", "/w/src/wrap.rs"];
        let probe = disk(&files);
        let found = |line: &str, path: &str| rust_module(line, Path::new(path), &probe);
        assert_eq!(found("mod wrap;", "/w/src/main.rs"), Some((4..8, "/w/src/wrap.rs".into())));
        assert_eq!(
            found("pub mod agent;", "/w/src/main.rs"),
            Some((8..13, "/w/src/agent/mod.rs".into()))
        );
        assert_eq!(
            found("pub(crate) mod view;", "/w/src/agent/mod.rs"),
            Some((15..19, "/w/src/agent/view.rs".into()))
        );
        assert_eq!(found("mod tests {", "/w/src/main.rs"), None);
        assert_eq!(found("mod gone;", "/w/src/main.rs"), None);
    }

    fn lines_defining(text: &str, name: &str) -> Vec<usize> {
        definitions_in(text, name)
            .into_iter()
            .map(|(_, line, _)| line)
            .collect()
    }

    #[test]
    fn definitions_are_found_by_how_languages_write_them() {
        let rust = "use crate::x;\npub(crate) fn render(a: u8) {}\nstruct Pane;\nimpl Pane {\n    pub async fn render(&self) {}\n}\nconst LIMIT: usize = 3;\nmacro_rules! keys {\n";
        assert_eq!(lines_defining(rust, "render"), vec![1, 4]);
        assert_eq!(lines_defining(rust, "Pane"), vec![2]);
        assert_eq!(lines_defining(rust, "LIMIT"), vec![6]);
        assert_eq!(lines_defining(rust, "keys"), vec![7]);

        let ts = "export default async function load() {}\nexport const api = 1;\nexport interface Props {}\ntype Id = string;\nclass View {\n  render(props: Props): void {\n    if (x) {\n  }\n}\n";
        assert_eq!(lines_defining(ts, "load"), vec![0]);
        assert_eq!(lines_defining(ts, "api"), vec![1]);
        assert_eq!(lines_defining(ts, "Props"), vec![2]);
        assert_eq!(lines_defining(ts, "Id"), vec![3]);
        assert_eq!(lines_defining(ts, "render"), vec![5]);
        assert!(lines_defining(ts, "if").is_empty());

        let python = "import os\nLIMIT = 3\nclass Job:\n    def run(self):\n        pass\n";
        assert_eq!(lines_defining(python, "LIMIT"), vec![1]);
        assert_eq!(lines_defining(python, "Job"), vec![2]);
        assert_eq!(lines_defining(python, "run"), vec![3]);

        let go = "func (s *Server) Serve() error {\nfunc main() {\ntype Server struct {\n";
        assert_eq!(lines_defining(go, "Serve"), vec![0]);
        assert_eq!(lines_defining(go, "Server"), vec![2]);

        // Uses are not definitions.
        assert!(lines_defining("let x = render();\nrender(1);\n", "render").is_empty());
        assert!(lines_defining("x == LIMIT\n", "LIMIT").is_empty());
        // Nor is a longer name that starts the same.
        assert!(lines_defining("fn render_all() {}\n", "render").is_empty());
    }

    #[test]
    fn types_and_functions_come_before_variables() {
        let text = "let view = 1;\nfn view() {}\n";
        assert_eq!(lines_defining(text, "view"), vec![1, 0]);
    }

    #[test]
    fn the_name_under_the_pointer_is_a_whole_word() {
        let line = "    let pane = self.active_pane();";
        assert_eq!(name_at(line, 10), Some((8..12, "pane")));
        assert_eq!(name_at(line, 8), Some((8..12, "pane")));
        assert_eq!(name_at(line, 12), Some((8..12, "pane")));
        assert_eq!(name_at(line, 22), Some((20..31, "active_pane")));
        assert_eq!(name_at(line, 2), None);
        assert_eq!(name_at("a 42 b", 3), None);
    }

    #[test]
    fn the_nearest_definition_above_a_use_wins_in_its_own_file() {
        let text = "let a = 1;\nuse(a);\nlet a = 2;\nuse(a);\n";
        let cancel = AtomicBool::new(false);
        let found = find("a", Path::new("/w/x.rs"), text, (3, 4), &[], &cancel).unwrap();
        assert_eq!(found.line, 2);
        let found = find("a", Path::new("/w/x.rs"), text, (1, 4), &[], &cancel).unwrap();
        assert_eq!(found.line, 0);
        // On the definition itself there is nowhere to go.
        assert!(find("a", Path::new("/w/x.rs"), text, (2, 4), &[], &cancel).is_none());
    }

    #[test]
    fn other_files_of_the_same_language_are_searched() {
        let dir = std::env::temp_dir().join(format!("nexus-definition-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in [
            ("src/a.rs", "fn main() { helper(); }\n"),
            ("src/util.rs", "pub fn helper() {}\n"),
            ("scripts/helper.py", "def helper():\n    pass\n"),
            ("web/app.ts", "export function helper() {}\n"),
        ] {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let files: Vec<Indexed> = ["scripts/helper.py", "src/a.rs", "src/util.rs", "web/app.ts"]
            .iter()
            .map(|relative| Indexed::new(&dir, relative))
            .collect();
        let cancel = AtomicBool::new(false);
        let from = dir.join("src/a.rs");
        let found =
            find("helper", &from, "fn main() { helper(); }\n", (0, 13), &files, &cancel).unwrap();
        assert_eq!(found.path, dir.join("src/util.rs"));
        assert_eq!((found.line, found.range), (0, 7..13));
        let from = dir.join("web/other.tsx");
        let found = find("helper", &from, "helper()\n", (0, 1), &files, &cancel).unwrap();
        assert_eq!(found.path, dir.join("web/app.ts"));
        assert!(find("missing", &from, "", (0, 0), &files, &cancel).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
