//! Issue text may rank candidates, but can never introduce a new path. Even
//! fallback excerpts must come from regular source blobs at the bound SHA.
use super::*;
use std::{cmp::Reverse, collections::HashSet, sync::LazyLock};
use willdeep_core::judge::redact_credentials_preserving_layout;

const MAX_PATHS: usize = 4;
const MAX_TITLE_BYTES: usize = 512;
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_EXCERPT_BYTES: usize = 6 * 1024;
const LEADING_CONTEXT_BYTES: usize = 1024;
static SYMBOL: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?-u:\b[a-zA-Z][a-zA-Z_0-9]{7,}\b)").expect("source identifier")
});
const MAX_LABELS: usize = 32;
const MAX_LABEL_BYTES: usize = 128;
const MAX_PACKET_BYTES: usize = 96 * 1024;

fn source_path(path: &str) -> bool {
    if !policy::safe_path(path)
        || !path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
    {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if lower.split('/').any(|part| {
        matches!(
            part,
            "vendor" | "node_modules" | "target" | "dist" | "build" | "generated"
        )
    }) || [
        "credential",
        "secret",
        "password",
        "private_key",
        "private-key",
        "id_rsa",
        "id_ed25519",
        "api_key",
        "api-key",
        "access_token",
        "access-token",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return false;
    }
    const EXTENSIONS: &[&str] = &[
        "rs", "js", "ts", "jsx", "tsx", "py", "go", "java", "kt", "swift", "rb", "c", "cpp", "h",
        "hpp", "cs", "php", "vue", "svelte", "css", "html", "md",
    ];
    lower
        .rsplit_once('.')
        .is_some_and(|(_, ext)| EXTENSIONS.contains(&ext))
}

pub(super) fn select<'a>(tree: &'a [String], issue: &github::Issue) -> Vec<&'a str> {
    let report = format!(
        "{} {}",
        prefix(&issue.title, MAX_TITLE_BYTES),
        prefix(&issue.body, MAX_BODY_BYTES)
    )
    .to_ascii_lowercase();
    let mut terms = HashSet::new();
    for word in report.split(|c: char| !c.is_ascii_alphanumeric() && !"_./-".contains(c)) {
        terms.insert(word);
        terms.extend(
            word.split(['/', '.', '_', '-'])
                .filter(|part| part.len() >= 3),
        );
        if let Some(name) = word.rsplit('/').next() {
            terms.insert(name);
        }
    }
    let mut ranked = Vec::new();
    for path in tree.iter().filter(|p| source_path(p)) {
        let lower = path.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or_default();
        let score = if terms.contains(lower.as_str()) {
            4
        } else if terms.contains(name) {
            3
        } else if lower
            .split(['/', '.', '_', '-'])
            .any(|part| part.len() >= 3 && part != "src" && terms.contains(part))
        {
            2
        } else if matches!(
            lower.as_str(),
            "readme.md" | "src/lib.rs" | "src/main.rs" | "src/index.ts" | "main.go" | "main.py"
        ) {
            1
        } else {
            continue;
        };
        ranked.push((Reverse(score), path.as_str()));
    }
    ranked.sort_unstable();
    ranked.dedup();
    ranked
        .into_iter()
        .take(MAX_PATHS)
        .map(|(_, path)| path)
        .collect()
}

fn prefix(s: &str, bytes: usize) -> &str {
    &s[..s.floor_char_boundary(bytes.min(s.len()))]
}

// Redact fields before JSON encoding: keys, quotes and escaped newlines in a
// serialized message can obscure credential boundaries from token redactors.
pub(in crate::automations) fn redact(text: &str) -> String {
    static ASSIGNMENT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?im)\b(?:[\w-]*_)?(?:api[_-]?key|access[_-]?key|private[_-]?key|secret|password|passwd|token|authorization|cookie)["']?[ \t]*(?:=>|=|:)[ \t]*[^\r\n]+"#)
            .expect("triage redaction pattern")
    });
    if text.contains("PRIVATE KEY-----") {
        return "[REDACTED]".into();
    }
    let mut value =
        redact_credentials_preserving_layout(&ASSIGNMENT.replace_all(text, "[REDACTED]"));
    value.retain(|ch| (!ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
        && !matches!(ch, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'));
    value
}

pub(super) fn summary(text: &str) -> String {
    clean(redact(text).trim())
}

pub(super) fn title(text: &str) -> String {
    prefix(&summary(text), MAX_TITLE_BYTES).to_owned()
}

// Prefer the most specific identifier mentioned in the report. Match whole
// tokens in already redacted text so a window cannot split off a secret.
fn excerpt<'a>(source: &'a str, symbols: &HashSet<&str>) -> &'a str {
    if source.len() <= MAX_EXCERPT_BYTES || symbols.is_empty() {
        return prefix(source, MAX_EXCERPT_BYTES);
    }
    let start = SYMBOL
        .find_iter(source)
        .filter(|m| symbols.contains(m.as_str()))
        .max_by_key(|m| (m.len(), Reverse(m.start())))
        .map_or(0, |m| m.start().saturating_sub(LEADING_CONTEXT_BYTES));
    prefix(
        &source[source.floor_char_boundary(start)..],
        MAX_EXCERPT_BYTES,
    )
}

/// Scoped to a single page and binding. Cache only bounded, redacted excerpts.
pub(super) struct Snapshot<'a> {
    binding: &'a Binding,
    tree: Vec<String>,
    excerpts: BTreeMap<String, (u64, Value)>,
}

impl<'a> Snapshot<'a> {
    pub(super) fn new(binding: &'a Binding, tree: Vec<String>) -> Self {
        Self {
            binding,
            tree,
            excerpts: BTreeMap::new(),
        }
    }

    pub(super) async fn packet<F: Future<Output = Result<String>> + Send>(
        &mut self,
        issue: &github::Issue,
        load: impl Fn(Binding, String) -> F + Send,
    ) -> Result<(String, Vec<&str>)> {
        let mut paths = Vec::with_capacity(MAX_PATHS);
        let mut excerpts = Vec::with_capacity(MAX_PATHS);
        let title = title(&issue.title);
        let body = redact(&issue.body);
        let body = prefix(&body, MAX_BODY_BYTES);
        let symbols: HashSet<_> = [title.as_str(), body]
            .into_iter()
            .flat_map(|s| SYMBOL.find_iter(s).map(|m| m.as_str()))
            .collect();
        for path in select(&self.tree, issue) {
            if let Some((number, entry)) = self.excerpts.get(path)
                && (*number == issue.number || entry["truncated"] == false)
            {
                paths.push(path);
                excerpts.push(entry.clone());
                continue;
            }
            let source = match load(self.binding.clone(), path.to_owned()).await {
                Ok(source) => source,
                Err(error) if error.is::<std::string::FromUtf8Error>() => continue,
                Err(error) => return Err(error),
            };
            if source.contains('\0') || source.contains("PRIVATE KEY-----") {
                continue;
            }
            paths.push(path);
            let source = redact(&source);
            let entry = json!({"path": path, "text": excerpt(&source, &symbols), "truncated": source.len() > MAX_EXCERPT_BYTES});
            self.excerpts
                .insert(path.to_owned(), (issue.number, entry.clone()));
            excerpts.push(entry);
        }
        let labels: Vec<_> = issue
            .labels
            .iter()
            .take(MAX_LABELS)
            .map(|label| prefix(&summary(label), MAX_LABEL_BYTES).to_owned())
            .collect();
        let input = json!({
            "base_sha": self.binding.base_sha,
            "issue": {
                "number": issue.number,
                "title": title,
                "body": body,
                "labels": labels,
            },
            "excerpts": excerpts,
        })
        .to_string();
        ensure!(
            input.len() <= MAX_PACKET_BYTES,
            "Triage context exceeded input limit"
        );
        Ok((input, paths))
    }
}
