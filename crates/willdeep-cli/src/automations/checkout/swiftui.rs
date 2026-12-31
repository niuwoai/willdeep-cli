//! Local-only checks for presentation edits. Parse complete candidate files,
//! then type-check the changed, self-contained expressions against SwiftUI.
//! Never run project scripts, app code, macros or a model-supplied command.
use super::super::{changed, git, paths, validate_scope};
use super::{Check, LOG_LIMIT, Snapshot, active, run, sandbox};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{LazyLock, atomic::AtomicBool},
    time::Instant,
};

const MAX_VIEWS: usize = 32;
const MAX_EXPRESSION: usize = 4096;
static START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^(Image|Text|Label|Spacer|Divider|Color|Rectangle|RoundedRectangle|Circle|Capsule|HStack|VStack|ZStack)\s*\("
).unwrap()
});

/// Pair expressions by position, requiring identical source outside them.
/// Stack headers can be checked with an empty child; their real children
/// remain in the comparison. Never omit an unrelated logic change.
fn partition(source: &str) -> (Vec<Option<&str>>, Vec<String>) {
    let mut lines = source.lines().peekable();
    let mut rest = Vec::new();
    let mut views = Vec::new();
    while let Some(line) = lines.next() {
        let text = line.trim();
        if !START.is_match(text) {
            rest.push(Some(line));
            continue;
        }
        let mut expression = text.to_owned();
        if text.ends_with('{') {
            expression.push_str(" EmptyView() }");
        } else {
            while let Some(next) = lines.next_if(|s| s.trim_start().starts_with('.')) {
                expression.push('\n');
                expression.push_str(next.trim());
            }
        }
        rest.push(None);
        views.push(expression);
    }
    (rest, views)
}

fn probes(before: &str, after: &str) -> Result<Vec<String>> {
    ensure!(
        after.lines().any(|s| s.trim() == "import SwiftUI"),
        "not a SwiftUI file"
    );
    let (old, left) = partition(before);
    let (new, right) = partition(after);
    ensure!(old == new, "change exceeds standalone SwiftUI expressions");
    let mut result = Vec::new();
    for (a, b) in left.into_iter().zip(right) {
        if a == b {
            continue;
        }
        for expr in [a, b] {
            let literal = expr.strip_suffix("{ EmptyView() }").unwrap_or(&expr);
            ensure!(
                expr.len() <= MAX_EXPRESSION && !literal.contains(['#', ';', '\\', '/', '{', '}']),
                "unsupported view expression"
            );
            result.push(expr);
        }
    }
    ensure!(!result.is_empty(), "no SwiftUI expression changed");
    Ok(result)
}

fn source(dir: &Path, revision: &str, file: &str) -> Result<String> {
    let entry = git(dir, &["ls-tree", "-z", revision, "--", file])?;
    ensure!(
        entry.starts_with("100644 blob ") && entry.ends_with(&format!("\t{file}\0")),
        "expected regular Swift source"
    );
    git(dir, &["cat-file", "blob", &format!("{revision}:{file}")])
}

fn compiler(cmd: Command, deadline: Instant, cancel: &AtomicBool) -> Result<()> {
    let (status, out, err) = run(cmd, deadline, cancel, LOG_LIMIT)?;
    ensure!(
        !out.truncated
            && !err.truncated
            && status.success()
            && !willdeep_core::sandbox::looks_like_denial(&err.log()),
        "Swift compiler failed or produced incomplete evidence"
    );
    Ok(())
}

fn typecheck(
    snapshot: &Snapshot,
    views: &[String],
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<()> {
    ensure!(
        !views.is_empty() && views.len() <= MAX_VIEWS * 2,
        "invalid view count"
    );
    let mut module = String::from("import SwiftUI\n");
    for (idx, view) in views.iter().enumerate() {
        module.push_str(&format!(
            "@MainActor func view{idx}() -> some View {{\n{view}\n}}\n"
        ));
    }
    fs::write(snapshot.source.join("Views.swift"), module)?;
    compiler(sandbox::swift(snapshot, true)?, deadline, cancel)
}

pub(super) fn check(
    dir: &Path,
    base: &str,
    head: &str,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<Check> {
    let delta = changed(dir, base, head)?;
    let files: Vec<_> = paths(&delta).map(String::from).collect();
    ensure!(
        (1..=16).contains(&files.len()) && files.iter().all(|s| s.ends_with(".swift")),
        "invalid Swift scope"
    );
    validate_scope(&files)?;
    let snapshot = Snapshot::empty(dir.parent().context("missing checkout parent")?)?;
    let mut parse = sandbox::swift(&snapshot, false)?;
    let mut views = Vec::new();
    for (idx, file) in files.iter().enumerate() {
        active(deadline, cancel)?;
        let old = source(dir, base, file)?;
        let new = source(dir, head, file)?;
        views.extend(probes(&old, &new)?);
        let name = format!("Source{idx}.swift");
        fs::write(snapshot.source.join(&name), new)?;
        parse.arg(name);
    }
    compiler(parse, deadline, cancel)?;
    typecheck(&snapshot, &views, deadline, cancel)?;
    Ok(Check {
        passed: true,
        output: format!(
            "SwiftUI: parsed {} complete Swift source file(s); type-checked {} changed view expression(s), both baseline and candidate, against macOS SwiftUI. Stack headers use empty children. Static checks only; no app build, rendering or XCTest.",
            files.len(),
            views.len() / 2
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROW: &str = "import SwiftUI\nHStack(alignment: .top) {\nImage(systemName: \"star\")\n.font(.system(size: 9))\n.padding(.top, 1)\n}";

    #[test]
    fn standalone_modifiers_and_stack_headers_are_covered() -> Result<()> {
        let new = ROW.replace(".top)", ".center)").replace("9", "14").replace(
            ".padding(.top, 1)",
            ".frame(maxHeight: .infinity, alignment: .center)",
        );
        let views = probes(ROW, &new)?;
        assert_eq!(views.len(), 4);
        assert!(views[3].contains("maxHeight"));
        Ok(())
    }

    #[test]
    fn unsupported_changes_cannot_inherit_passing_evidence() {
        let edit = ROW.replace("9", "14");
        for new in [
            ROW.to_owned(),
            format!("{edit}\nrun()"),
            edit.replace("14", "#macro()"),
            edit.replace("14", "14); fatalError("),
            edit.replace("SwiftUI", "Foundation"),
        ] {
            assert!(probes(ROW, &new).is_err());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires Command Line Tools and Seatbelt"]
    fn compiler_accepts_real_views_and_rejects_invalid_modifiers() -> Result<()> {
        let snapshot = Snapshot::empty(&std::env::temp_dir())?;
        let deadline = Instant::now() + std::time::Duration::from_secs(240);
        let cancel = AtomicBool::new(false);
        let views = probes(ROW, &ROW.replace("9", "14"))?;
        typecheck(&snapshot, &views, deadline, &cancel)?;
        assert!(
            typecheck(
                &snapshot,
                &["Image(systemName: \"star\").invalidModifier()".into()],
                deadline,
                &cancel
            )
            .is_err()
        );
        Ok(())
    }
}
