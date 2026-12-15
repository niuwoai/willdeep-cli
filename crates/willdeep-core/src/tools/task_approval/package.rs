//! Preflight the code selected by a package-manager command. Never forward
//! script bodies, manifest fields, or their hashes to the judge or the log.
use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Check {
    Local,
    Unverified,
    Package {
        cwd: PathBuf,
        target: String,
        hooks: Vec<String>,
        digest: [u8; 32],
    },
}

impl Check {
    // Called only after local_check has matched the exact command shape.
    pub(super) fn capture(workspace: &Path, cwd: &Path, command: &str) -> Self {
        let mut words = command.split_ascii_whitespace();
        if !matches!(words.next(), Some("npm" | "pnpm" | "yarn")) {
            return Self::Local;
        }
        words
            .next_back()
            .and_then(|target| Self::package(workspace, cwd, target))
            .unwrap_or(Self::Unverified)
    }

    fn package(workspace: &Path, cwd: &Path, target: &str) -> Option<Self> {
        // Require a bounded, regular local file. Do not guess whether a
        // particular package manager will climb to an ancestor workspace.
        let raw = read_workspace_preview(workspace, &cwd.join("package.json")).ok()?;
        let manifest: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let scripts = manifest.get("scripts")?.as_object()?;
        let mut digest = Sha256::new();
        if let Some(manager) = manifest.get("packageManager") {
            let value = manager.as_str()?;
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value.as_bytes());
        } else {
            digest.update(u64::MAX.to_be_bytes());
        }
        let mut hooks = Vec::new();
        for prefix in ["pre", "", "post"] {
            let name = format!("{prefix}{target}");
            let Some(value) = scripts.get(&name) else {
                if prefix.is_empty() {
                    return None;
                }
                continue;
            };
            let body = value.as_str()?;
            if body.trim().is_empty()
                || child_command_is_sensitive(body)
                || contains_sensitive_command(body)
                || crate::safety::reaches_outside_workspace(body)
                || crate::safety::classify(body) == CommandSafety::AlwaysDangerous
            {
                return None;
            }
            for value in [&name[..], body] {
                digest.update((value.len() as u64).to_be_bytes());
                digest.update(value.as_bytes());
            }
            hooks.push(name);
        }
        Some(Self::Package {
            cwd: cwd.to_owned(),
            target: target.to_owned(),
            hooks,
            digest: digest.finalize().into(),
        })
    }

    pub(super) fn current(&self, workspace: &Path) -> bool {
        match self {
            Self::Package { cwd, target, .. } => {
                Self::package(workspace, cwd, target).as_ref() == Some(self)
            }
            Self::Unverified | Self::Local => true,
        }
    }

    pub(super) fn review_note(&self, revoked: bool) -> Option<String> {
        let note = match self {
            Self::Local => return None,
            Self::Unverified => "Cannot verify a bounded local package.json script. Review the scripts before allowing this run.".to_owned(),
            Self::Package { hooks, .. } => format!("package.json · {}", hooks.join(" → ")),
        };
        Some(if revoked {
            format!(
                "Package scripts changed or became unverifiable. Previous task approval revoked.\n{note}"
            )
        } else {
            note
        })
    }
}
