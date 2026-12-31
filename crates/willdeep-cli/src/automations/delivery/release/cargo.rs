//! Keep Cargo package identities and associated release metadata in lockstep.
//! No manifest commands, generators or build scripts are executed here.
use super::*;

const WORKSPACE_CRATES: [&str; 4] = [
    "willdeep",
    "willdeep-core",
    "willdeep-runtime-client",
    "willdeep-runtime-protocol",
];
const WEB_RELEASE: [&str; 5] = [
    "web/package.json",
    "desktop/package.json",
    "desktop/tauri.conf.json",
    "npm/willdeep/package.json",
    "npm/willdeep/install-manifest.json",
];

pub(super) fn managed(path: &str) -> bool {
    matches!(
        path,
        "cargo.toml"
            | "cargo.lock"
            | "desktop/cargo.toml"
            | "desktop/cargo.lock"
            | "docs/architecture.md"
    ) || WEB_RELEASE.contains(&path)
}

fn replace(text: &mut String, before: &str, after: &str) -> Result<()> {
    ensure!(text.matches(before).count() == 1, INVALID);
    *text = text.replacen(before, after, 1);
    Ok(())
}

fn lockfile(text: &str, names: &[&str], version: &str, new: &str) -> Result<String> {
    let mut updated = text.to_owned();
    for name in names {
        let prefix = format!("name = \"{name}\"\nversion = ");
        replace(
            &mut updated,
            &format!("{prefix}\"{version}\""),
            &format!("{prefix}\"{new}\""),
        )?;
    }
    Ok(updated)
}

fn manifest(text: &str, version: &str, new: &str, workspace: bool) -> Result<String> {
    let mut updated = text.to_owned();
    let old_line = format!("version = \"{version}\"");
    let new_line = format!("version = \"{new}\"");
    replace(
        &mut updated,
        &format!("\n{old_line}\n"),
        &format!("\n{new_line}\n"),
    )?;
    if workspace {
        for name in ["willdeep-runtime-client", "willdeep-runtime-protocol"] {
            let line = text
                .lines()
                .find(|s| s.starts_with(&format!("{name} = ")) && s.contains(&old_line))
                .context(INVALID)?;
            replace(&mut updated, line, &line.replace(&old_line, &new_line))?;
        }
    }
    Ok(updated)
}

fn json(text: &str, version: &str, new: &str, tag: bool) -> Result<String> {
    let parsed: Value = serde_json::from_str(text)?;
    ensure!(parsed["version"] == version, INVALID);
    let mut updated = text.to_owned();
    replace(
        &mut updated,
        &format!("\"version\": \"{version}\""),
        &format!("\"version\": \"{new}\""),
    )?;
    if tag {
        ensure!(
            parsed["assets"]
                .as_object()
                .is_some_and(|map| map.is_empty()),
            INVALID
        );
        replace(
            &mut updated,
            &format!("\"tag\": \"v{version}\""),
            &format!("\"tag\": \"v{new}\""),
        )?;
    }
    Ok(updated)
}

pub(super) fn prepare(
    has: impl Fn(&str) -> bool,
    read: impl Fn(&str) -> Result<String>,
) -> Result<Plan> {
    let root = read("Cargo.toml")?;
    let parsed = root.parse::<toml::Table>()?;
    let workspace =
        has("crates/willdeep-cli/Cargo.toml") && has("scripts/check_release_version.rb");
    let package = if workspace {
        parsed.get("workspace").and_then(|v| v.get("package"))
    } else {
        parsed.get("package")
    }
    .context(INVALID)?;
    let version = package
        .get("version")
        .and_then(|v| v.as_str())
        .context(INVALID)?;
    let new = next(version)?;
    let mut plan = Plan::new(version.to_owned())?;
    let updated = manifest(&root, version, &new, workspace)?;
    plan.files
        .insert("Cargo.toml".into(), (Some(root), updated));
    if workspace || has("Cargo.lock") {
        let lock = read("Cargo.lock")?;
        let single;
        let names: &[&str] = if workspace {
            &WORKSPACE_CRATES
        } else {
            single = [package
                .get("name")
                .and_then(|v| v.as_str())
                .context(INVALID)?];
            &single
        };
        let after = lockfile(&lock, names, version, &new)?;
        plan.files.insert("Cargo.lock".into(), (Some(lock), after));
    }
    if workspace {
        let desktop = read("desktop/Cargo.toml")?;
        let updated = manifest(&desktop, version, &new, false)?;
        plan.files
            .insert("desktop/Cargo.toml".into(), (Some(desktop), updated));
        let lock = read("desktop/Cargo.lock")?;
        let after = lockfile(&lock, &["willdeep-desktop"], version, &new)?;
        plan.files
            .insert("desktop/Cargo.lock".into(), (Some(lock), after));
        for path in WEB_RELEASE {
            let before = read(path)?;
            let after = json(
                &before,
                version,
                &new,
                path.ends_with("install-manifest.json"),
            )?;
            plan.files.insert(path.into(), (Some(before), after));
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_updates_all_release_manifests() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let plan = prepare(
            |p| root.join(p).is_file(),
            |p| Ok(std::fs::read_to_string(root.join(p))?),
        )?;
        assert_eq!(plan.files.len(), 9);
        let new = next(&plan.version)?;
        assert!(plan.files.values().all(|(_, after)| after.contains(&new)));
        Ok(())
    }
    #[test]
    fn does_not_change_dependency_versions() -> Result<()> {
        let before = "[package]\nname = \"example\"\nversion = \"1.0.0\"\n[dependencies]\nother = \"1.0.0\"\n";
        let plan = prepare(|_| false, |_| Ok(before.into()))?;
        assert_eq!(
            plan.files["Cargo.toml"].1,
            before.replacen("1.0.0", "1.0.0-rc1", 1)
        );
        Ok(())
    }
}
