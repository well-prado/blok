//! What a node's source files import, read without running them: relative paths, third-party
//! packages, and code that widens its own search path. One reader per language family; every
//! other local language is read for the path literals its include forms take.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

/// One import found in a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Import {
    /// 1-based line of the import.
    pub line: usize,
    pub kind: ImportKind,
}

/// What an import reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImportKind {
    /// A path relative to the importing file's folder (`../lib/model`), `/`-separated.
    Relative(String),
    /// A path from the filesystem root (`/srv/lib.js`).
    Absolute(String),
    /// A third-party package by the name the code imports (`zod`, `yaml`, `@scope/pkg`).
    Package(String),
    /// Code that reaches outside the folder in a way no path names (`sys.path.insert`, `@/lib`).
    Escape(String),
}

/// The source languages a node folder may hold, by file extension.
pub(crate) fn language_of(path: &Path) -> Option<Lang> {
    let ext = path.extension()?.to_str()?;
    let lang = match ext {
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx" | "tsx" => Lang::Js,
        "py" => Lang::Python,
        "rb" => Lang::Ruby,
        "php" => Lang::Php,
        "ex" | "exs" | "go" | "rs" | "swift" | "java" | "kt" | "cs" | "dart" => Lang::Other,
        _ => return None,
    };
    // Type declarations describe code; they import nothing at run time.
    if path.to_str().is_some_and(|p| p.ends_with(".d.ts")) {
        return None;
    }
    Some(lang)
}

/// A family of languages read the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Js,
    Python,
    Ruby,
    Php,
    Other,
}

/// The imports of one source file.
pub(crate) fn imports(lang: Lang, src: &str) -> Vec<Import> {
    let comments = match lang {
        Lang::Js | Lang::Other => Comments::C,
        Lang::Python | Lang::Ruby => Comments::Hash,
        Lang::Php => Comments::CAndHash,
    };
    let text = Text {
        kept: strip_comments(src, comments, true),
        masked: strip_comments(src, comments, false),
    };
    match lang {
        Lang::Js => js_imports(&text),
        Lang::Python => python_imports(&text.masked),
        Lang::Ruby => ruby_imports(&text),
        Lang::Php | Lang::Other => path_literals(&text),
    }
}

/// A source file without its comments, twice, byte for byte the same length as the source:
/// `kept` keeps the inside of string literals, `masked` blanks it. Patterns match on `masked`, so
/// a keyword inside a string (`name="from"` in an HTML template) is never read as code, and the
/// quoted path is then read from `kept` at the same offsets.
struct Text {
    kept: String,
    masked: String,
}

impl Text {
    fn spec(&self, quoted: &regex::Match<'_>) -> &str {
        self.kept
            .get(quoted.start()..quoted.end())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comments {
    /// `//` and `/* */`.
    C,
    /// `#`.
    Hash,
    /// `//`, `/* */` and `#` (PHP).
    CAndHash,
}

/// Blanks comments (and, unless `keep_strings`, the inside of string literals) with spaces,
/// keeping every newline so line numbers hold. Quotes are `'`, `"` and `` ` ``; a backslash
/// escapes the next character.
fn strip_comments(src: &str, comments: Comments, keep_strings: bool) -> String {
    let c_style = matches!(comments, Comments::C | Comments::CAndHash);
    let hash = matches!(comments, Comments::Hash | Comments::CAndHash);
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let blank = |out: &mut String, c: char| {
        if c == '\n' {
            out.push('\n');
        } else {
            out.extend(std::iter::repeat_n(' ', c.len_utf8()));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if (c_style && c == '/' && next == Some('/')) || (hash && c == '#') {
            while i < chars.len() && chars[i] != '\n' {
                blank(&mut out, chars[i]);
                i += 1;
            }
        } else if c_style && c == '/' && next == Some('*') {
            out.push_str("  ");
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                blank(&mut out, chars[i]);
                i += 1;
            }
            if i < chars.len() {
                out.push_str("  ");
            }
            i += 2;
        } else if matches!(c, '\'' | '"' | '`') {
            out.push(c);
            i += 1;
            while i < chars.len() && chars[i] != c && !(c != '`' && chars[i] == '\n') {
                let escaped = chars[i] == '\\';
                let len = if escaped { 2 } else { 1 };
                for &ch in chars.iter().skip(i).take(len) {
                    if keep_strings {
                        out.push(ch);
                    } else {
                        blank(&mut out, ch);
                    }
                }
                i += len;
            }
            if let Some(&end) = chars.get(i) {
                out.push(end);
            }
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

#[allow(clippy::expect_used)]
pub(crate) fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static isolation regex is valid")
}

static JS_SPEC: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?:\bfrom|(?:^|[^.\w$])import\s*\(?|(?:^|[^.\w$])require\s*\()\s*["'`]([^"'`\n]+)["'`]"#,
    )
});
static PY_FROM: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?m)^[ \t]*from[ \t]+(\.*)([\w.]*)[ \t]+import\b"));
static PY_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?m)^[ \t]*import[ \t]+([\w.]+(?:[ \t]+as[ \t]+\w+)?(?:[ \t]*,[ \t]*[\w.]+(?:[ \t]+as[ \t]+\w+)?)*)",
    )
});
static PY_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\bsys\.path\s*(?:\.\s*(?:insert|append|extend)\b|\+=|=)"));
static RB_RELATIVE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"\brequire_relative\s*\(?\s*["']([^"'\n]+)["']"#));
static RB_REQUIRE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?:^|[^.\w])(?:require|load)\s*\(?\s*["']([^"'\n]+)["']"#));
static RB_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?:\$LOAD_PATH|\$:)\s*(?:<<|\.\s*(?:unshift|push|concat)\b)"));
static PATH_LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"\b(?:require|require_once|include|include_once|require_file|load_file|include_str|include_bytes|path|import)\b([^"'\n;]{0,40})["']([^"'\n]+)["']"#,
    )
});

pub(crate) fn line_at(src: &str, offset: usize) -> usize {
    src[..offset].matches('\n').count() + 1
}

fn js_imports(text: &Text) -> Vec<Import> {
    JS_SPEC
        .captures_iter(&text.masked)
        .filter_map(|cap| {
            let spec = cap.get(1)?;
            Some(Import {
                line: line_at(&text.masked, spec.start()),
                kind: classify_js(text.spec(&spec)),
            })
        })
        .collect()
}

/// The packages a JavaScript file imports with a statement, so whenever it loads. An `import(..)`
/// or `require(..)` call may sit behind a test of the runtime and is not one.
pub(crate) fn js_loads(src: &str) -> Vec<String> {
    let text = Text {
        kept: strip_comments(src, Comments::C, true),
        masked: strip_comments(src, Comments::C, false),
    };
    let called = |all: &str| {
        all.trim_end_matches(['"', '\'', '`'])
            .trim_end()
            .ends_with('(')
    };
    JS_SPEC
        .captures_iter(&text.masked)
        .filter_map(|cap| {
            let (all, spec) = (cap.get(0)?, cap.get(1)?);
            let before = text.masked.get(all.start()..spec.start())?;
            (!called(before)).then(|| text.spec(&spec).to_owned())
        })
        .collect()
}

fn classify_js(spec: &str) -> ImportKind {
    if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
        return ImportKind::Relative(spec.to_owned());
    }
    if spec.starts_with('/') || spec.starts_with("file:") {
        return ImportKind::Absolute(spec.trim_start_matches("file://").to_owned());
    }
    if spec.starts_with("@/") || spec.starts_with("~/") || spec.starts_with('#') {
        return ImportKind::Escape(format!("imports \"{spec}\" through a path alias"));
    }
    let mut parts = spec.split('/');
    let first = parts.next().unwrap_or_default();
    let name = if first.starts_with('@') {
        format!("{first}/{}", parts.next().unwrap_or_default())
    } else {
        first.to_owned()
    };
    ImportKind::Package(name)
}

fn python_imports(src: &str) -> Vec<Import> {
    let mut found = Vec::new();
    for cap in PY_FROM.captures_iter(src) {
        let (Some(dots), Some(module)) = (cap.get(1), cap.get(2)) else {
            continue;
        };
        let line = line_at(src, dots.start());
        let kind = if dots.as_str().is_empty() {
            python_absolute(module.as_str())
        } else {
            // `from . import x` is the package itself; each further dot is one folder up.
            let ups = dots.as_str().len() - 1;
            let mut rel = if ups == 0 {
                "./".to_owned()
            } else {
                "../".repeat(ups)
            };
            rel.push_str(&module.as_str().replace('.', "/"));
            ImportKind::Relative(rel)
        };
        found.push(Import { line, kind });
    }
    for cap in PY_IMPORT.captures_iter(src) {
        let Some(list) = cap.get(1) else { continue };
        let line = line_at(src, list.start());
        for item in list.as_str().split(',') {
            let module = item.split_whitespace().next().unwrap_or_default();
            found.push(Import {
                line,
                kind: python_absolute(module),
            });
        }
    }
    for m in PY_PATH.find_iter(src) {
        found.push(Import {
            line: line_at(src, m.start()),
            kind: ImportKind::Escape("changes sys.path".to_owned()),
        });
    }
    found
}

/// An absolute Python import: a package by its top-level name. Whether that name is the node's
/// own file or the standard library is decided where the folder is known.
fn python_absolute(module: &str) -> ImportKind {
    ImportKind::Package(module.split('.').next().unwrap_or_default().to_owned())
}

fn ruby_imports(text: &Text) -> Vec<Import> {
    let src = text.masked.as_str();
    let mut found = Vec::new();
    for cap in RB_RELATIVE.captures_iter(src) {
        let Some(spec) = cap.get(1) else { continue };
        let path = text.spec(&spec);
        let rel = if path.starts_with('.') {
            path.to_owned()
        } else {
            format!("./{path}")
        };
        found.push(Import {
            line: line_at(src, spec.start()),
            kind: ImportKind::Relative(rel),
        });
    }
    for cap in RB_REQUIRE.captures_iter(src) {
        let Some(spec) = cap.get(1) else { continue };
        let path = text.spec(&spec);
        let kind = if path.starts_with("./") || path.starts_with("../") {
            ImportKind::Relative(path.to_owned())
        } else if path.starts_with('/') {
            ImportKind::Absolute(path.to_owned())
        } else {
            ImportKind::Package(path.split('/').next().unwrap_or_default().to_owned())
        };
        found.push(Import {
            line: line_at(src, spec.start()),
            kind,
        });
    }
    for m in RB_PATH.find_iter(src) {
        found.push(Import {
            line: line_at(src, m.start()),
            kind: ImportKind::Escape("changes $LOAD_PATH".to_owned()),
        });
    }
    found
}

/// Path literals in an include form: `require __DIR__ . '/../lib/x.php'`, `#[path = "../x.rs"]`,
/// `import '../lib/x.dart'`, `Code.require_file("../x.ex", __DIR__)`.
fn path_literals(text: &Text) -> Vec<Import> {
    let src = text.masked.as_str();
    PATH_LITERAL
        .captures_iter(src)
        .filter_map(|cap| {
            let between = cap.get(1)?.as_str();
            let spec = cap.get(2)?;
            let path = text.spec(&spec);
            if !(path.starts_with("./") || path.starts_with("../") || path.starts_with('/')) {
                return None;
            }
            let from_dir = between.contains("__DIR__") || between.contains("__FILE__");
            let kind = if path.starts_with('/') && !from_dir {
                ImportKind::Absolute(path.to_owned())
            } else {
                ImportKind::Relative(format!("./{}", path.trim_start_matches('/')))
            };
            Some(Import {
                line: line_at(src, spec.start()),
                kind,
            })
        })
        .collect()
}

/// Node.js built-in modules: a bare `fs` is `node:fs`.
pub(crate) const NODE_BUILTINS: &str = "assert async_hooks buffer child_process cluster console \
    constants crypto dgram diagnostics_channel dns domain events fs http http2 https inspector \
    module net os path perf_hooks process punycode querystring readline repl stream \
    string_decoder sys test timers tls trace_events tty url util v8 vm wasi worker_threads zlib";

/// The Python 3 standard library's top-level modules (`sys.stdlib_module_names`).
pub(crate) const PYTHON_STDLIB: &str = "abc aifc antigravity argparse array ast asynchat \
    asyncio asyncore atexit audioop base64 bdb binascii bisect builtins bz2 cProfile calendar \
    cgi cgitb chunk cmath cmd code codecs codeop collections colorsys compileall concurrent \
    configparser contextlib contextvars copy copyreg crypt csv ctypes curses dataclasses datetime \
    dbm decimal difflib dis distutils doctest email encodings ensurepip enum errno faulthandler \
    fcntl filecmp fileinput fnmatch fractions ftplib functools gc genericpath getopt getpass \
    gettext glob graphlib grp gzip hashlib heapq hmac html http idlelib imaplib imghdr imp \
    importlib inspect io ipaddress itertools json keyword lib2to3 linecache locale logging lzma \
    mailbox mailcap marshal math mimetypes mmap modulefinder msilib msvcrt multiprocessing netrc \
    nis nntplib nt ntpath nturl2path numbers opcode operator optparse os ossaudiodev pathlib pdb \
    pickle pickletools pipes pkgutil platform plistlib poplib posix posixpath pprint profile \
    pstats pty pwd py_compile pyclbr pydoc pydoc_data pyexpat queue quopri random re readline \
    reprlib resource rlcompleter runpy sched secrets select selectors shelve shlex shutil signal \
    site smtpd smtplib sndhdr socket socketserver spwd sqlite3 sre_compile sre_constants \
    sre_parse ssl stat statistics string stringprep struct subprocess sunau symtable sys \
    sysconfig syslog tabnanny tarfile telnetlib tempfile termios textwrap this threading time \
    timeit tkinter token tokenize tomllib trace traceback tracemalloc tty turtle turtledemo types \
    typing unicodedata unittest urllib uu uuid venv warnings wave weakref webbrowser winreg \
    winsound wsgiref xdrlib xml xmlrpc zipapp zipfile zipimport zlib zoneinfo __future__";

/// Ruby's standard library and default gems that ship with it.
pub(crate) const RUBY_STDLIB: &str = "abbrev base64 benchmark bigdecimal cgi coverage csv date \
    delegate did_you_mean digest drb English erb etc fcntl fiddle fileutils find forwardable \
    getoptlong io ipaddr irb json logger matrix monitor mutex_m net nkf objspace observer open3 \
    open-uri openssl optparse ostruct pathname pp prettyprint prime pstore psych racc rdoc \
    readline reline resolv ripper securerandom set shellwords singleton socket stringio strscan \
    syslog tempfile time timeout tmpdir tsort un uri weakref yaml zlib";

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(lang: Lang, src: &str) -> Vec<(usize, ImportKind)> {
        imports(lang, src)
            .into_iter()
            .map(|i| (i.line, i.kind))
            .collect()
    }

    #[test]
    fn js_reads_every_import_form_and_skips_comments() {
        let src = "import { a } from \"../lib/model\";\n\
                   // import x from \"../../nope\";\n\
                   const b = require('./local');\n\
                   export * from '@scope/pkg/sub';\n\
                   const c = await import(\"zod\");\n\
                   import \"node:crypto\";\n\
                   const url = \"https://example.com//x\"; import y from '@/lib/y';\n\
                   obj.import('../not-an-import');";
        assert_eq!(
            kinds(Lang::Js, src),
            vec![
                (1, ImportKind::Relative("../lib/model".into())),
                (3, ImportKind::Relative("./local".into())),
                (4, ImportKind::Package("@scope/pkg".into())),
                (5, ImportKind::Package("zod".into())),
                (6, ImportKind::Package("node:crypto".into())),
                (
                    7,
                    ImportKind::Escape("imports \"@/lib/y\" through a path alias".into())
                ),
            ]
        );
    }

    #[test]
    fn js_loads_leaves_out_what_a_call_imports() {
        let src = "import { a } from \"bun\";\nimport 'bun:ffi';\n\
                   const db = Bun ? await import(\"bun:sqlite\") : require( 'x' );\n\
                   // import \"nope\";\nexport * from `y`;";
        assert_eq!(js_loads(src), ["bun", "bun:ffi", "y"]);
    }

    #[test]
    fn python_reads_relative_absolute_and_path_changes() {
        let src = "\"\"\"from ..doc import nothing\"\"\"\n\
                   from ..lib.model import row  # comment\n\
                   from . import helpers\n\
                   import json, yaml as y\n\
                   import sys; sys.path.insert(0, '..')";
        assert_eq!(
            kinds(Lang::Python, src),
            vec![
                (2, ImportKind::Relative("../lib/model".into())),
                (3, ImportKind::Relative("./".into())),
                (4, ImportKind::Package("json".into())),
                (4, ImportKind::Package("yaml".into())),
                (5, ImportKind::Package("sys".into())),
                (5, ImportKind::Escape("changes sys.path".into())),
            ]
        );
    }

    #[test]
    fn ruby_php_and_others_read_their_include_forms() {
        let rb =
            "require_relative '../lib/x'\nrequire 'json'\nrequire \"stripe\"\n$LOAD_PATH << '..'";
        assert_eq!(
            kinds(Lang::Ruby, rb),
            vec![
                (1, ImportKind::Relative("../lib/x".into())),
                (2, ImportKind::Package("json".into())),
                (3, ImportKind::Package("stripe".into())),
                (4, ImportKind::Escape("changes $LOAD_PATH".into())),
            ]
        );
        let php = "<?php\nrequire_once __DIR__ . '/../../lib/x.php';\n# include '../no.php';";
        assert_eq!(
            kinds(Lang::Php, php),
            vec![(2, ImportKind::Relative("./../../lib/x.php".into()))]
        );
        let rs = "#[path = \"../shared/money.rs\"]\nmod money;\nconst T: &str = include_str!(\"./t.txt\");";
        assert_eq!(
            kinds(Lang::Other, rs),
            vec![
                (1, ImportKind::Relative("./../shared/money.rs".into())),
                (3, ImportKind::Relative("././t.txt".into())),
            ]
        );
    }
}
