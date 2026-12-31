//! Release files belong to the host. Generate them once from the pinned base,
//! never from model output or a previous repair's incremented version.
use super::*;
use policy::DevelopPipeline;
use regex::Regex;
use std::collections::BTreeMap;
mod cargo;

const LOG: &str = "CHANGELOG.md";
const DOCS: [&str; 3] = [
    "PRODUCT_OVERVIEW.md",
    "ARCHITECTURE.md",
    "docs/ARCHITECTURE.md",
];
const INVALID: Block = Block("Missing, ambiguous or inconsistent release metadata");
type Files = BTreeMap<String, (Option<String>, String)>;

pub(super) fn managed(path: &str) -> bool {
    let name = path.to_ascii_lowercase();
    cargo::managed(&name)
        || matches!(
            name.as_str(),
            "changelog.md"
                | "product_overview.md"
                | "architecture.md"
                | "package.json"
                | "version"
                | "scripts/check_release_versions.rb"
        )
        || name.ends_with("/appversion.swift")
        || name.contains(".xcodeproj/")
}

fn next(version: &str) -> Result<String> {
    let pattern = Regex::new(
        r"^((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))(?:-rc([1-9][0-9]*))?$",
    )?;
    let parts = pattern.captures(version).context(INVALID)?;
    let rc = parts.get(2).map_or("0", |v| v.as_str()).parse::<u64>()?;
    Ok(format!(
        "{}-rc{}",
        &parts[1],
        rc.checked_add(1).context(INVALID)?
    ))
}

fn setting(text: &str, key: &str) -> Result<String> {
    let pattern = Regex::new(&format!(r"(?m)^[ \t]*{key} = ([^;\r\n]+);[ \t]*$"))?;
    let mut values = pattern.captures_iter(text);
    let value = values.next().context(INVALID)?[1].to_owned();
    ensure!(values.all(|v| v[1] == value), INVALID);
    Ok(value)
}

struct Plan {
    files: Files,
    version: String,
    build: Option<(u64, u64)>,
}

impl Plan {
    fn new(version: String) -> Result<Self> {
        next(&version)?;
        Ok(Self {
            files: Files::new(),
            version,
            build: None,
        })
    }

    fn xcode(project: &str, pbx: String, swift: String) -> Result<Self> {
        let version = setting(&pbx, "MARKETING_VERSION")?;
        let build = setting(&pbx, "CURRENT_PROJECT_VERSION")?.parse::<u64>()?;
        let new_build = build.checked_add(1).context(INVALID)?;
        let new = next(&version)?;
        let literal = format!("static let value = \"{version}\"");
        ensure!(build > 0 && swift.matches(&literal).count() == 1, INVALID);
        let updated = swift.replace(&literal, &format!("static let value = \"{new}\""));
        let settings = pbx
            .replace(
                &format!("MARKETING_VERSION = {version};"),
                &format!("MARKETING_VERSION = {new};"),
            )
            .replace(
                &format!("CURRENT_PROJECT_VERSION = {build};"),
                &format!("CURRENT_PROJECT_VERSION = {new_build};"),
            );
        ensure!(
            setting(&settings, "CURRENT_PROJECT_VERSION")? == new_build.to_string(),
            INVALID
        );
        let mut plan = Self::new(version)?;
        plan.build = Some((build, new_build));
        plan.files.insert(
            format!("{project}/AppVersion.swift"),
            (Some(swift), updated),
        );
        plan.files.insert(
            format!("{project}.xcodeproj/project.pbxproj"),
            (Some(pbx), settings),
        );
        Ok(plan)
    }

    fn standard(path: &str, text: String) -> Result<Self> {
        let (version, updated) = if path == "package.json" {
            let json: Value = serde_json::from_str(&text)?;
            let old = json["version"].as_str().context(INVALID)?;
            let pattern = Regex::new(r#"("version"\s*:\s*")([^"]+)""#)?;
            let mut matches = pattern.captures_iter(&text);
            let field = matches.next().context(INVALID)?;
            ensure!(matches.next().is_none() && &field[2] == old, INVALID);
            let mut after = text.clone();
            after.replace_range(field.get(2).context(INVALID)?.range(), &next(old)?);
            (old.to_owned(), after)
        } else {
            let old = text.trim();
            (old.to_owned(), text.replacen(old, &next(old)?, 1))
        };
        let mut plan = Self::new(version)?;
        plan.files.insert(path.into(), (Some(text), updated));
        Ok(plan)
    }

    fn docs(&mut self, path: &str, text: String, date: &str) -> Result<()> {
        let old = format!("当前版本：v{}", self.version);
        let line = text
            .lines()
            .take(5)
            .find(|line| line.contains("当前版本："))
            .context(INVALID)?;
        let version = line
            .split_once("当前版本：v")
            .context(INVALID)?
            .1
            .split([' ', '（'])
            .next();
        ensure!(version == Some(self.version.as_str()), INVALID);
        let mut header = line.replace(&old, &format!("当前版本：v{}", next(&self.version)?));
        if let Some((build, new)) = self.build {
            ensure!(header.contains(&format!("Build {build}）")), INVALID);
            header = header.replace(&format!("Build {build}）"), &format!("Build {new}）"));
        }
        let header = Regex::new(r"最后更新：\d{4}-\d{2}-\d{2}")?
            .replace(&header, format!("最后更新：{date}"));
        let updated = text.replacen(line, &header, 1);
        self.files.insert(path.into(), (Some(text), updated));
        Ok(())
    }

    fn changelog(&mut self, text: Option<String>, date: &str, notes: &str) -> Result<String> {
        let new = next(&self.version)?;
        let build = self
            .build
            .map(|(_, n)| format!("Build {n} "))
            .unwrap_or_default();
        let mut after = text.clone().unwrap_or_else(|| "# Changelog\n\n".into());
        ensure!(!after.contains(&format!("## [{new}]")), INVALID);
        let index = Regex::new(r"(?m)^## \[")?
            .find(&after)
            .map_or(after.len(), |m| m.start());
        if index < after.len() {
            ensure!(
                after[index..].starts_with(&format!("## [{}]", self.version)),
                INVALID
            );
        }
        let index = if index == after.len() && !after.ends_with('\n') {
            after.push('\n');
            after.len()
        } else {
            index
        };
        after.insert_str(
            index,
            &format!("## [{new}] - {date}\n\n### Fixed\n- {build}{notes}\n\n"),
        );
        self.files.insert(LOG.into(), (text, after));
        Ok(format!("v{new} {build}").trim().to_owned())
    }
}

fn blob(dir: &Path, rev: &str, path: &str) -> Result<String> {
    ensure!(
        candidate::safe_name(path) && candidate::regular(dir, path)?,
        INVALID
    );
    let data = checkout::git(dir, &["cat-file", "blob", &format!("{rev}:{path}")])?;
    ensure!(
        !data.contains('\0') && !data.contains("PRIVATE KEY-----"),
        INVALID
    );
    Ok(data)
}

pub(in crate::automations) fn generate(
    dir: &Path,
    base: &str,
    native: bool,
    date: &str,
    notes: &str,
) -> Result<(String, Files)> {
    let (paths, _) = checkout::test_paths(dir, base, base)?;
    let has = |name: &str| paths.iter().any(|p| p == name);
    let read = |path: &str| blob(dir, base, path);
    let mut plan = if native {
        let mut projects = paths
            .iter()
            .filter_map(|p| p.strip_suffix(".xcodeproj/project.pbxproj"))
            .filter(|p| !p.contains('/'));
        let name = projects.next().context(INVALID)?;
        ensure!(
            projects.next().is_none()
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            INVALID
        );
        Plan::xcode(
            name,
            read(&format!("{name}.xcodeproj/project.pbxproj"))?,
            read(&format!("{name}/AppVersion.swift"))?,
        )?
    } else {
        if has("Cargo.toml") {
            cargo::prepare(has, read)?
        } else {
            let path = if has("package.json") {
                "package.json"
            } else {
                "VERSION"
            };
            Plan::standard(path, read(path)?)?
        }
    };
    for path in DOCS {
        if has(path) {
            let text = read(path)?;
            if native || text.lines().take(5).any(|s| s.contains("当前版本：")) {
                plan.docs(path, text, date)?;
            }
        }
    }
    let label = plan.changelog(has(LOG).then(|| read(LOG)).transpose()?, date, notes)?;
    Ok((label, plan.files))
}

impl Delivery {
    pub(super) fn pipeline(&self) -> bool {
        self.run.automatic
            && self.run.approval.autonomous
            && self.config.develop_pipeline != DevelopPipeline::Off
    }
    pub(super) fn native_tests(&self) -> bool {
        self.pipeline() && self.config.develop_pipeline == DevelopPipeline::Xcode
    }

    pub(super) async fn release_files(&self) -> Result<(String, Files)> {
        ensure!(
            self.binding.branch == "develop"
                && self.run.builtin
                && self.run.approval.allow_pr
                && self.config.auto_merge,
            INVALID
        );
        let native = self.native_tests();
        ensure!(
            self.edit_paths()?.iter().all(|s| !managed(s)
                && (!native
                    || s.ends_with(".swift")
                        && !s.ends_with("Package.swift")
                        && !s.starts_with("scripts/"))),
            Block("Reserved release or native build path")
        );
        let at = self.run.events.first().context(INVALID)?.at;
        let date = chrono::DateTime::from_timestamp(i64::try_from(at)?, 0)
            .context(INVALID)?
            .format("%Y-%m-%d")
            .to_string();
        let notes = self
            .run
            .items()
            .map(|item| {
                let title: String = clean(&item.issue.title)
                    .chars()
                    .filter(|c| c.is_alphanumeric() || " ，、。".contains(*c))
                    .take(90)
                    .collect();
                format!("#{} {}", item.issue.number, title)
            })
            .collect::<Vec<_>>()
            .join(" / ");
        let base = self.run.base_sha.clone();
        let dir = self.dir();
        blocking(move || generate(&dir, &base, native, &date, &notes))
            .await
            .context(INVALID)
    }

    pub(super) async fn check_release(&self) -> Result<()> {
        if !self.pipeline() {
            return Ok(());
        }
        let (_, files) = self.release_files().await?;
        let head = self.run.head_sha.clone();
        let dir = self.dir();
        blocking(move || {
            for (path, (_, expected)) in files {
                ensure!(blob(&dir, &head, &path)? == expected, INVALID);
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixes_increment_rc_only() {
        assert_eq!(next("1.2.3").unwrap(), "1.2.3-rc1");
        assert_eq!(next("1.2.3-rc9").unwrap(), "1.2.3-rc10");
        for bad in [
            "1.2.3-rc0",
            "1.2.03",
            "1.2.3-rc18446744073709551615",
            "1.1.1-foo",
        ] {
            assert!(next(bad).is_err());
        }
    }
    #[test]
    fn xcode_keeps_all_versions_in_sync() -> Result<()> {
        let pbx = "MARKETING_VERSION = 1.2.3-rc3;\nCURRENT_PROJECT_VERSION = 466;\n".repeat(2);
        let swift = "static let value = \"1.2.3-rc3\"".to_string();
        let mut plan = Plan::xcode("Demo", pbx.clone(), swift.clone())?;
        assert!(Plan::xcode("Demo", pbx.replacen("466", "465", 1), swift).is_err());
        plan.docs(
            DOCS[0],
            "> 当前版本：v1.2.3-rc3（Build 466）".into(),
            "2026-12-31",
        )?;
        assert_eq!(
            plan.changelog(None, "2026-12-31", "#137")?,
            "v1.2.3-rc4 Build 467"
        );
        assert!(plan.files.values().all(|(_, s)| s.contains("1.2.3-rc4")));
        assert_eq!(
            plan.files["Demo.xcodeproj/project.pbxproj"]
                .1
                .matches("467")
                .count(),
            2
        );
        assert!(plan.files[LOG].1.contains("Build 467 #137"));
        Ok(())
    }
    #[test]
    fn package_preserves_format_and_rejects_stale_log() -> Result<()> {
        let before = "{ \"version\": \"1.2.3\", \"name\": \"demo\" }\n";
        let mut plan = Plan::standard("package.json", before.into())?;
        assert_eq!(
            plan.files["package.json"].1,
            before.replace("1.2.3", "1.2.3-rc1")
        );
        assert!(
            plan.changelog(Some("## [1.2.1]\n".into()), "2026-12-31", "#1")
                .is_err()
        );
        Ok(())
    }
}
