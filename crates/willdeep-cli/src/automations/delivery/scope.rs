//! Keep scope planning local. Preserve triage ranking, reserving room for
//! at least one safe path from each issue before filling the remaining budget.
use super::*;
use std::collections::BTreeMap;

const MAX_FILES: usize = MAX_BATCH_FILES;
// A workspace executor may list the entire tree. Bound reads and the search
// independently of the size of its report (at most three issues per batch).
const MAX_PROBES_PER_ISSUE: usize = MAX_FILES * 4;
const NO_SCOPE: &str = "No bounded set of safe sources covers the full batch";
type Sizes = BTreeMap<String, usize>;

fn fits(paths: &[String], sizes: &Sizes) -> bool {
    paths.len() <= MAX_FILES
        && paths.iter().map(|name| sizes[name]).sum::<usize>() <= candidate::MAX_FILES_BYTES
}

fn cover(groups: &[Vec<String>], sizes: &Sizes, chosen: &mut Vec<String>) -> bool {
    let Some((group, rest)) = groups.split_first() else {
        return true;
    };
    if group.iter().any(|p| chosen.contains(p)) {
        return cover(rest, sizes, chosen);
    }
    for name in group.iter().filter(|p| sizes.contains_key(*p)) {
        chosen.push(name.clone());
        if fits(chosen, sizes) && cover(rest, sizes, chosen) {
            return true;
        }
        chosen.pop();
    }
    false
}

fn select(groups: &[Vec<String>], sizes: &Sizes) -> Result<Vec<String>> {
    let mut chosen = Vec::new();
    ensure!(
        !groups.is_empty() && cover(groups, sizes, &mut chosen),
        Block(NO_SCOPE)
    );
    for i in 0..groups.iter().map(Vec::len).max().unwrap_or_default() {
        for path in groups.iter().filter_map(|group| group.get(i)) {
            if sizes.contains_key(path) && !chosen.contains(path) {
                chosen.push(path.clone());
                if !fits(&chosen, sizes) {
                    chosen.pop();
                }
            }
        }
    }
    Ok(chosen)
}

impl Delivery {
    pub(super) async fn narrow_scope(&mut self) -> Result<()> {
        if !self.run.builtin_paths.is_empty() {
            return Ok(());
        }
        let groups: Vec<_> = self
            .run
            .items()
            .map(|item| {
                item.assessment
                    .files
                    .iter()
                    .filter(|path| !self.pipeline() || !release::managed(path))
                    .filter(|path| {
                        !self.native_tests()
                            || (path.ends_with(".swift")
                                && !path.ends_with("Package.swift")
                                && !path.starts_with("scripts/"))
                    })
                    .take(MAX_PROBES_PER_ISSUE)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect();
        let dir = self.dir();
        let (paths, excluded) = blocking(move || {
            let names: std::collections::BTreeSet<_> = groups.iter().flatten().collect();
            let mut sizes = Sizes::new();
            for name in &names {
                if let Some(size) = candidate::eligible_size(&dir, name) {
                    sizes.insert(name.to_string(), size);
                }
            }
            Ok((select(&groups, &sizes), names.len() - sizes.len()))
        })
        .await?;
        self.guard()?;
        if excluded > 0 {
            self.record(
                "planning",
                &format!("Excluded unsafe or unavailable files: {excluded}"),
                |_| {},
            )?;
        }
        let paths = paths?;
        let note = format!(
            "Selected {} source files across {}",
            paths.len(),
            self.run.references()
        );
        self.record("planning", &note, |r| {
            r.builtin = true;
            r.builtin_paths = paths;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_ineligible_and_backtracks_to_cover_every_issue() {
        let groups = vec![
            vec!["private".into(), "large".into(), "small".into()],
            vec!["other".into()],
        ];
        let mut sizes = Sizes::from([
            ("large".into(), candidate::MAX_FILES_BYTES),
            ("other".into(), 5),
            ("small".into(), 5),
        ]);
        assert_eq!(select(&groups, &sizes).unwrap(), ["small", "other"]);
        sizes.remove("other");
        assert!(select(&groups, &sizes).is_err());
    }

    #[test]
    fn filters_binary_private_and_oversized_inputs_without_exposing_them() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("wd-scope-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        for (name, bytes) in [
            ("asset", vec![0, 1]),
            ("invalid", vec![255]),
            ("key.txt", b"PRIVATE KEY-----".to_vec()),
            ("large", vec![b'x'; candidate::MAX_FILES_BYTES + 1]),
        ] {
            std::fs::write(root.join(name), bytes).unwrap();
            assert_eq!(candidate::eligible_size(&root, name), None);
        }
        let text = "let token = value;\nlet visible = true;\n";
        std::fs::write(root.join("unit.rs"), text).unwrap();
        assert_eq!(candidate::eligible_size(&root, "unit.rs"), Some(text.len()));
        assert_eq!(candidate::eligible_size(&root, "../unit.rs"), None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
