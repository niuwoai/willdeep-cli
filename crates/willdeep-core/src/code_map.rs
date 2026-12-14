//! A small, query-scoped source map. All links are lexical hints, never resolved
//! types or proof that a test covers a particular branch. No index or daemon.
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use regex::Regex;
use serde::Serialize;

#[cfg(test)]
mod tests;

pub const DEFAULT_LIMIT: usize = 12;
pub const MAX_LIMIT: usize = 24;
const FILE_BYTES: usize = 1024 * 1024;
const TOTAL_BYTES: usize = 48 * FILE_BYTES;
const MAX_FILES: usize = 12_000;
const MAX_HITS: usize = 4096;

// A burst of slash commands or concurrent workers must not multiply the
// workspace-sized buffer unboundedly. The permit stays with the blocking task.
static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Debug, Serialize)]
pub struct CodeMap {
    pub files_scanned: usize,
    pub partial: bool,
    pub more_results: bool,
    pub hits: Vec<Hit>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub kind: Kind,
    pub path: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enclosing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub snippet: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Match,
    Definition,
    Call,
    Test,
    Reference,
}

pub async fn lookup(root: &Path, query: &str, limit: usize) -> io::Result<CodeMap> {
    let query = query.trim();
    if query.is_empty() || query.len() > 512 || query.contains(['\r', '\n']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one query of 1–512 bytes",
        ));
    }
    let root = root.to_owned();
    let query = query.to_owned();
    let permit = SCANS.acquire().await.map_err(io::Error::other)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let deadline = Instant::now() + Duration::from_secs(5);
        let (files, partial) = sources(&root, deadline)?;
        build(&files, &query, limit.clamp(1, MAX_LIMIT), deadline, partial)
    })
    .await
    .map_err(io::Error::other)?
}

struct Source {
    path: String,
    text: String,
    test: bool,
}

fn sources(root: &Path, deadline: Instant) -> io::Result<(Vec<Source>, bool)> {
    let root = root.canonicalize()?;
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a workspace directory",
        ));
    }
    let mut files = Vec::new();
    let mut remaining = TOTAL_BYTES;
    let mut partial = false;
    let walk = WalkBuilder::new(&root)
        .follow_links(false)
        .require_git(false)
        .parents(false)
        .sort_by_file_path(Path::cmp)
        .filter_entry(|entry| {
            entry.depth() == 0
                || !matches!(
                    entry.file_name().to_str(),
                    Some(
                        ".git"
                            | "target"
                            | "node_modules"
                            | "dist"
                            | "vendor"
                            | "build"
                            | "__pycache__"
                    )
                )
        })
        .build();
    for entry in walk {
        if files.len() == MAX_FILES || remaining == 0 || Instant::now() >= deadline {
            partial = true;
            break;
        }
        let Ok(entry) = entry else {
            partial = true;
            continue;
        };
        let path = entry.path();
        if !entry.file_type().is_some_and(|ty| ty.is_file())
            || !matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some(
                    "rs" | "ts"
                        | "tsx"
                        | "js"
                        | "jsx"
                        | "mjs"
                        | "cjs"
                        | "vue"
                        | "svelte"
                        | "py"
                        | "rb"
                        | "go"
                        | "java"
                        | "kt"
                        | "swift"
                        | "c"
                        | "h"
                        | "cpp"
                        | "hpp"
                        | "cc"
                        | "cs"
                        | "php"
                        | "scala"
                        | "lua"
                        | "dart"
                        | "sh"
                )
            )
        {
            continue;
        }
        let Ok(relative) = path.strip_prefix(&root) else {
            continue;
        };
        let Some(relative) = relative.to_str() else {
            partial = true;
            continue;
        };
        if relative.ends_with(".min.js") {
            continue;
        }
        if relative.chars().any(unsafe_char) {
            partial = true;
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            partial = true;
            continue;
        };
        let cap = remaining.min(FILE_BYTES);
        if meta.len() > cap as u64 {
            partial = true;
            continue;
        }
        let mut text = String::new();
        let read = std::fs::File::open(path)
            .and_then(|file| file.take(cap as u64 + 1).read_to_string(&mut text));
        if read.is_err() || text.len() > cap {
            partial = true;
            continue;
        }
        remaining -= text.len();
        if text.contains('\0') {
            continue;
        }
        let path = relative.replace(std::path::MAIN_SEPARATOR, "/");
        let test = path
            .split('/')
            .any(|part| matches!(part, "test" | "tests" | "__tests__" | "spec"))
            || path.rsplit('/').next().is_some_and(|name| {
                name.starts_with("test_")
                    || name.split('.').any(|part| {
                        matches!(part, "test" | "tests" | "spec")
                            || part.ends_with("_tests")
                            || part.ends_with("_test")
                            || part.ends_with("Test")
                    })
            });
        files.push(Source { path, text, test });
    }
    Ok((files, partial))
}

// Match only paths returned by the filtered walk. Never open a user-supplied path.
fn location(query: &str) -> Option<(&str, usize)> {
    let query = query.strip_prefix("-->").unwrap_or(query).trim();
    let (prefix, end) = query.rsplit_once(':')?;
    let number = end.parse::<usize>().ok()?;
    let (path, line) = prefix
        .rsplit_once(':')
        .and_then(|(path, n)| n.parse::<usize>().ok().map(|n| (path, n)))
        .unwrap_or((prefix, number));
    let path = path.strip_prefix("./").unwrap_or(path);
    path.rsplit('/')
        .next()?
        .contains('.')
        .then_some((path, line))
}

fn symbol(query: &str) -> Option<&str> {
    let query = query.strip_suffix("()").unwrap_or(query);
    let mut last = None;
    for part in query.split("::").flat_map(|s| s.split('.')) {
        if !part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
        last = Some(part);
    }
    last
}

#[derive(Clone, Copy)]
struct Site<'a> {
    file: usize,
    line: usize,
    text: &'a str,
    name: Option<&'a str>,
    kind: Kind,
    via: Option<&'a str>,
}

// Recognize common named declarations, including Rust qualifiers, Go receivers,
// Python async functions and JS arrow functions. Indentation bounds the scope.
static DECL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        ^(?:(?:pub(?:\([^)]*\))?|export|default|async|unsafe|const|public|private|
              static|open|override|final|protected)\s+)*
        (?:
            (?:fn|function\*?|def|func(?:\s+\([^)]+\))?|fun|class|struct|trait|enum|interface|type)
            \s+([a-zA-Z_][a-zA-Z0-9_]*)
          | (?:const|let|var)\s+([a-zA-Z_][a-zA-Z0-9_]*)\s*=\s*
            (?:async\s+)?(?:function\b|\([^)]*\)\s*=>)
        )",
    )
    .unwrap()
});

// Typed signatures are ambiguous in languages with pattern matching, e.g.
// Rust's 'if let Some(x) = f() {'. Limit this rule to C-style languages.
static TYPED_DECL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        ^(?:[a-zA-Z_][a-zA-Z0-9_]*[<>\[\]?]*\s+)+
        ([a-zA-Z_][a-zA-Z0-9_]*)\s*\([^;{}]*\)\s*(?:\{|const\s*\{)",
    )
    .unwrap()
});

fn declaration(line: &str, typed: bool) -> Option<&str> {
    if !line.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    if let Some(captures) = DECL.captures(line) {
        return captures
            .get(1)
            .or_else(|| captures.get(2))
            .map(|m| m.as_str());
    }
    if !typed || line.starts_with("return ") || line.starts_with("else ") {
        return None;
    }
    TYPED_DECL.captures(line)?.get(1).map(|m| m.as_str())
}

fn is_comment(line: &str) -> bool {
    line.starts_with("//")
        || line.starts_with("/*")
        || line.starts_with("* ")
        || (line.starts_with('#') && !line.starts_with("#["))
}

fn scan<'a>(
    files: &'a [Source],
    pattern: Option<&Regex>,
    at: Option<(&str, usize)>,
    identifier: bool,
    hits: &mut Vec<Site<'a>>,
    deadline: Instant,
) -> bool {
    let related = !hits.is_empty();
    for (file, src) in files.iter().enumerate() {
        if Instant::now() >= deadline {
            return true;
        }
        if at.is_some_and(|(path, _)| path != src.path)
            || pattern.is_some_and(|re| !re.is_match(&src.text))
        {
            continue;
        }
        let typed = matches!(
            src.path.rsplit('.').next(),
            Some("java" | "cs" | "c" | "h" | "cpp" | "cc" | "hpp")
        );
        let mut scopes: Vec<(usize, Site)> = Vec::new();
        let mut test_indent = None;
        let mut test_attr = false;
        for (n, text) in src.text.lines().enumerate() {
            if n % 256 == 0 && Instant::now() >= deadline {
                return true;
            }
            let line = n + 1;
            let code = text.trim_start();
            let indent = text.len() - code.len();
            let comment = is_comment(code);
            let mut decl = None;
            if !code.is_empty() && !comment {
                if code.starts_with("#[cfg(test)]")
                    || code.starts_with("#[test]")
                    || code.starts_with("#[tokio::test")
                    || code.starts_with("@Test")
                {
                    test_attr = true;
                } else if !code.starts_with("#[") {
                    if !code.starts_with(')') && test_indent.is_some_and(|i| indent <= i) {
                        test_indent = None
                    }
                    if test_attr {
                        test_indent = Some(indent);
                        test_attr = false;
                    }
                }
                // A closing parameter list often aligns with a multiline declaration.
                let continuing = code.starts_with(')') || code == "where" || code == "{";
                while !continuing && scopes.last().is_some_and(|(i, _)| *i >= indent) {
                    scopes.pop();
                }
                if code.len() <= 2048
                    && let Some(name) = declaration(code, typed)
                {
                    decl = Some(name);
                    scopes.push((
                        indent,
                        Site {
                            file,
                            line,
                            text,
                            name: decl,
                            kind: Kind::Definition,
                            via: None,
                        },
                    ));
                }
            }
            if at.is_some_and(|(_, target)| line != target) {
                continue;
            }
            let found = pattern.and_then(|re| re.find(text));
            if at.is_none() && found.is_none() {
                continue;
            }
            if related && comment {
                continue;
            }
            let scope = scopes.last().map(|(_, site)| *site);
            let test = src.test || test_indent.is_some();
            let via = found.filter(|_| related).map(|m| m.as_str());
            let kind = if at.is_some() {
                Kind::Match
            } else if test {
                Kind::Test
            } else if !identifier {
                Kind::Match
            } else if decl.is_some_and(|d| Some(d) == found.map(|m| m.as_str())) {
                Kind::Definition
            } else if !comment
                && found.is_some_and(|m| text[m.end()..].trim_start().starts_with(['(', '!']))
            {
                Kind::Call
            } else {
                Kind::Reference
            };
            if related && kind == Kind::Definition {
                continue;
            }
            hits.push(Site {
                file,
                line,
                text,
                name: scope.and_then(|site| site.name),
                kind,
                via,
            });
            if !related
                && kind == Kind::Match
                && !test
                && let Some(parent) = scope
                && parent.line != line
            {
                hits.push(parent);
            }
            if hits.len() >= MAX_HITS {
                return true;
            }
        }
    }
    false
}

fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn snippet(text: &str, needle: &str) -> String {
    let safe = crate::judge::redact_credentials(text);
    let start = safe
        .find(needle)
        .map(|n| safe[..n].chars().count().saturating_sub(52))
        .unwrap_or_default();
    let mut chars = safe.chars().skip(start).filter(|c| !unsafe_char(*c));
    let mut out = if start > 0 {
        "…".to_owned()
    } else {
        String::new()
    };
    out.extend(chars.by_ref().take(180));
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn build(
    files: &[Source],
    query: &str,
    limit: usize,
    deadline: Instant,
    mut partial: bool,
) -> io::Result<CodeMap> {
    let at = location(query);
    let id = symbol(query);
    let regex = |s: &str| Regex::new(s).map_err(io::Error::other);
    let pattern = match (at, id) {
        (Some(_), _) => None,
        (_, Some(name)) => Some(regex(&format!(r"\b{}\b", regex::escape(name)))?),
        _ => Some(regex(&regex::escape(query))?),
    };
    let mut sites = Vec::new();
    partial |= scan(
        files,
        pattern.as_ref(),
        at,
        id.is_some(),
        &mut sites,
        deadline,
    );
    // Follow the function containing a diagnostic, or the callers of a symbol.
    // Bound the fan-out and avoid common names that produce unrelated results.
    let mut pivots = Vec::new();
    for site in &sites {
        if matches!(site.kind, Kind::Match | Kind::Call)
            && let Some(name) = site.name
            && name.len() >= 4
            && Some(name) != id
            && !matches!(
                name,
                "main" | "init" | "test" | "default" | "render" | "build" | "handle" | "start"
            )
            && !pivots.contains(&name)
        {
            pivots.push(name);
            if pivots.len() == 3 {
                break;
            }
        }
    }
    if sites.len() < MAX_HITS && !pivots.is_empty() {
        let links = regex(&format!(r"\b(?:{})\b", pivots.join("|")))?;
        partial |= scan(files, Some(&links), None, true, &mut sites, deadline);
    }
    let mut seen = BTreeSet::new();
    sites.retain(|site| seen.insert((site.file, site.line)));
    let mut kinds = BTreeSet::new();
    let mut paths = BTreeSet::new();
    let mut ranked = sites
        .into_iter()
        .map(|site| {
            let indirect = site.via.is_some();
            let first = kinds.insert((indirect, site.kind));
            let unique = paths.insert((indirect, site.kind, site.file));
            ((!first, indirect, !unique, site.kind), site)
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(key, _)| *key);
    let more_results = ranked.len() > limit;
    let hits = ranked
        .into_iter()
        .take(limit)
        .map(|(_, site)| {
            let snippet = snippet(site.text, site.via.or(id).unwrap_or(query));
            Hit {
                kind: site.kind,
                path: files[site.file].path.clone(),
                line: site.line,
                enclosing: site.name.map(str::to_owned),
                via: site.via.map(str::to_owned),
                snippet,
            }
        })
        .collect();
    Ok(CodeMap {
        files_scanned: files.len(),
        partial,
        more_results,
        hits,
    })
}
