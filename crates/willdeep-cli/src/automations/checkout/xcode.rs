//! Host-only native test path. Never reachable through user/model command parsing.
use super::*;
use serde_json::Value;

fn project(root: &Path) -> Result<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".xcodeproj")) {
            ensure!(
                !stem.is_empty() && stem.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                "unsupported project name"
            );
            names.push(stem.to_owned());
        }
    }
    ensure!(names.len() == 1, "expected one Xcode project");
    Ok(names.remove(0))
}

fn command(snapshot: &Snapshot, program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(&snapshot.source)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "en_US.UTF-8")
        .env("HOME", &snapshot.temp)
        .env("TMPDIR", &snapshot.temp)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn summary(data: &[u8]) -> Result<Check> {
    let report: Value = serde_json::from_slice(data)?;
    let passed = report["passedTests"]
        .as_u64()
        .context("missing XCTest count")?;
    let total = report["totalTestCount"]
        .as_u64()
        .context("missing test total")?;
    ensure!(total > 0 && passed <= total, "invalid XCTest count");
    let ok = report["result"] == "Passed"
        && passed == total
        && report["failedTests"] == 0
        && report["skippedTests"] == 0;
    let mut output = format!("Native XCTest: {passed}/{total} passed. Release metadata checked.");
    if !ok {
        for failure in report["testFailures"]
            .as_array()
            .into_iter()
            .flatten()
            .take(6)
        {
            if let Some(name) = failure["testName"].as_str() {
                output.push_str(&format!(
                    "\nFailed: {}",
                    name.chars().take(160).collect::<String>()
                ));
            }
        }
    }
    Ok(Check { passed: ok, output })
}

// Reuse only a private copy of a matching local cache. Xcode enforces Package.resolved.
fn packages(snapshot: &Snapshot, name: &str, deadline: Instant, cancel: &AtomicBool) -> Result<()> {
    let lock = snapshot.source.join(format!(
        "{name}.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved"
    ));
    if !lock.try_exists()? {
        return Ok(());
    }
    let data: Value = serde_json::from_slice(&std::fs::read(lock)?)?;
    let pins = data["pins"]
        .as_array()
        .context("missing Swift package pins")?;
    let Some(home) = std::env::var_os("HOME") else {
        return Ok(());
    };
    let derived = Path::new(&home).join("Library/Developer/Xcode/DerivedData");
    if !derived.try_exists()? {
        return Ok(());
    }
    for entry in std::fs::read_dir(derived)? {
        let entry = entry?;
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(&format!("{name}-"))
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let cache = entry.path().join("SourcePackages");
        let Ok(state) = std::fs::read_to_string(cache.join("workspace-state.json")) else {
            continue;
        };
        if !pins.iter().all(|p| {
            p["state"]["revision"]
                .as_str()
                .is_some_and(|rev| state.contains(rev))
        }) {
            continue;
        }
        let mut copy = command(snapshot, "/bin/cp");
        copy.arg("-cR")
            .arg(&cache)
            .arg(snapshot.temp.join("SourcePackages"));
        ensure!(
            run(copy, deadline, cancel, LOG_LIMIT)?.0.success(),
            "cannot copy Swift package cache"
        );
        break;
    }
    Ok(())
}

fn execute(snapshot: &Snapshot, deadline: Instant, cancel: &AtomicBool) -> Result<Check> {
    let name = project(&snapshot.source)?;
    let script = "scripts/check_release_versions.rb";
    if snapshot.source.join(script).try_exists()? {
        let mut ruby = command(snapshot, "/usr/bin/ruby");
        ruby.args([script, "--root", ".", "--report-dir"])
            .arg(snapshot.temp.join("versions"));
        let (status, out, _) = run(ruby, deadline, cancel, LOG_LIMIT)?;
        ensure!(
            status.success() && !out.truncated && out.log().contains("Result: **PASS**"),
            "release version checks failed"
        );
    }
    packages(snapshot, &name, deadline, cancel)?;
    let bundle = snapshot.temp.join("Tests.xcresult");
    let mut build = command(snapshot, "/usr/bin/xcodebuild");
    build
        .args([
            "test",
            "-quiet",
            "-project",
            &format!("{name}.xcodeproj"),
            "-scheme",
            &name,
            "-destination",
            &format!(
                "platform=macOS,arch={}",
                if cfg!(target_arch = "aarch64") {
                    "arm64"
                } else {
                    "x86_64"
                }
            ),
            "-parallel-testing-enabled",
            "NO",
            "-jobs",
            "4",
            "-derivedDataPath",
        ])
        .arg(snapshot.temp.join("DerivedData"))
        .arg("-resultBundlePath")
        .arg(&bundle)
        .arg("-clonedSourcePackagesDirPath")
        .arg(snapshot.temp.join("SourcePackages"))
        .args([
            "-disableAutomaticPackageResolution",
            "-skipPackageUpdates",
            &format!("-only-testing:{name}Tests"),
            "CODE_SIGN_IDENTITY=-",
            "DEVELOPMENT_TEAM=",
            "ENABLE_HARDENED_RUNTIME=NO",
            "GENERATE_INFOPLIST_FILE=YES",
            &format!(
                "PRODUCT_BUNDLE_IDENTIFIER=local.willdeep.tests.{}",
                uuid::Uuid::new_v4()
            ),
            "COMPILER_INDEX_STORE_ENABLE=NO",
        ]);
    let (status, _, err) = run(build, deadline, cancel, LOG_LIMIT)?;
    if !status.success() {
        let diagnostic = err
            .log()
            .lines()
            .filter(|s| s.contains("error:") || s.contains("failed"))
            .take(4)
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(Check {
            passed: false,
            output: format!("Native XCTest failed ({status})\n{diagnostic}"),
        });
    }
    let mut results = command(snapshot, "/usr/bin/xcrun");
    results
        .args(["xcresulttool", "get", "test-results", "summary", "--path"])
        .arg(&bundle);
    let (status, out, _) = run(results, deadline, cancel, LOG_LIMIT)?;
    ensure!(
        status.success() && !out.truncated,
        "missing XCTest evidence"
    );
    summary(&out.bytes)
}

pub(in crate::automations) fn check_xcode(
    dir: &Path,
    base: &str,
    head: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Check> {
    ensure!(cfg!(target_os = "macos"), "XCTest requires macOS");
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("invalid timeout")?;
    let _lock = acquire(
        Path::new("/tmp/willdeep-automation-heavy-v1.lock"),
        deadline,
        cancel,
    )?;
    verify(dir, head)?;
    let (_, changes) = super::super::test_paths(dir, base, head)?;
    ensure!(
        changes.iter().all(|s| !s.starts_with("scripts/")
            && !s.ends_with("Package.swift")
            && !s.ends_with("Package.resolved")),
        "native build inputs changed"
    );
    let snapshot = Snapshot::create_in(dir, head, None, &std::env::temp_dir())?;
    let check = execute(&snapshot, deadline, cancel)?;
    active(deadline, cancel)?;
    verify(dir, head)?;
    Ok(check)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_real_passing_tests() {
        let mut data = serde_json::json!({"result":"Passed","totalTestCount":3,"passedTests":3,"failedTests":0,"skippedTests":0});
        assert!(summary(data.to_string().as_bytes()).unwrap().passed);
        data["skippedTests"] = 1.into();
        assert!(!summary(data.to_string().as_bytes()).unwrap().passed);
        data["totalTestCount"] = 0.into();
        assert!(summary(data.to_string().as_bytes()).is_err());
        assert!(summary(b"{}").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires explicitly trusted macOS checkout and Xcode"]
    fn trusted_xcode_snapshot() -> Result<()> {
        let path = std::env::var("WILLDEEP_TRUSTED_XCODE_CHECKOUT")?;
        let root = Path::new(&path);
        let sha = super::super::super::git(root, &["rev-parse", "origin/develop"])?;
        let snapshot = Snapshot::create_in(root, sha.trim(), None, &std::env::temp_dir())?;
        let (version, files) = crate::automations::delivery::release::generate(
            root,
            sha.trim(),
            true,
            "2026-12-31",
            "#1 Native XCTest smoke test",
        )?;
        println!("{version}");
        for (path, (_, text)) in files {
            std::fs::write(snapshot.source.join(path), text)?;
        }
        let result = execute(
            &snapshot,
            Instant::now() + Duration::from_secs(2400),
            &AtomicBool::new(false),
        )?;
        println!("{}", result.output);
        ensure!(result.passed, "native verification failed");
        Ok(())
    }
}
