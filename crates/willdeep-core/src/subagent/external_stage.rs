//! An external process sees only a private copy of its explicitly named input.
//! A staging directory limits the exchanged files. The CLI's own sandbox must
//! still constrain what its process can read, write and execute elsewhere.

use crate::tools::{ToolRegistry, read_workspace_artifact};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

const FILE_LIMIT: usize = 512 * 1024;
// The native file_changes transaction accepts 4 MiB, counting both versions.
const STAGE_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Input {
    writable: bool,
    original: Option<String>,
}

pub(super) struct ExternalStage {
    workspace: PathBuf,
    path: PathBuf,
    identity: fs::Metadata,
    inputs: BTreeMap<String, Input>,
}

impl Drop for ExternalStage {
    fn drop(&mut self) {
        if self.owns_directory() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn relative(path: &Path) -> Result<String, String> {
    let denied = "external inputs require ordinary workspace-relative text file names";
    let name = path.to_str().ok_or(denied)?;
    if name.is_empty()
        || name.len() > 4096
        || path.components().count() > 32
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || name.chars().any(char::is_control)
        || name.contains(':')
    {
        return Err(denied.into());
    }
    #[cfg(windows)]
    let name = name.replace('\\', "/");
    #[cfg(not(windows))]
    let name = name.to_owned();
    if name.contains('\\')
        || name.split('/').any(|part| {
            let part = part.to_ascii_lowercase();
            part.is_empty()
                || part.starts_with('.')
                || part.ends_with(['.', ' '])
                || matches!(
                    part.as_str(),
                    "credentials" | "auth.json" | "secrets" | "id_dsa" | "id_ecdsa" | "id_ed448"
                )
                || part.starts_with("credentials.")
                || part.starts_with("secrets.")
                || [
                    ".key",
                    ".p8",
                    ".kdbx",
                    ".keystore",
                    ".exe",
                    ".com",
                    ".lnk",
                    ".bat",
                    ".cmd",
                ]
                .iter()
                .any(|suffix| part.ends_with(*suffix))
        })
        || crate::tools::child_command_is_sensitive(&name)
    {
        return Err(denied.into());
    }
    Ok(name)
}

// read_workspace_artifact pins path components and rejects symlinks, hard
// links, special files and oversized reads even if the file changes size.
fn read(root: &Path, name: &str, remaining: &mut usize) -> Result<Option<String>, String> {
    let bytes = match read_workspace_artifact(root, Path::new(name), FILE_LIMIT.min(*remaining)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(format!(
                "unsafe, oversized or unreadable external input: {name}"
            ));
        }
    };
    *remaining -= bytes.len();
    let text = String::from_utf8(bytes).map_err(|_| format!("not UTF-8: {name}"))?;
    if crate::judge::redact_shell_output(&text).as_ref() != text
        || crate::judge::redact_credentials_preserving_layout(&text) != text
        || text.contains('\0')
        || text
            .lines()
            .any(|line| line.starts_with("-----BEGIN ") && line.contains("PRIVATE KEY"))
    {
        return Err(format!("binary or private key material in {name}"));
    }
    Ok(Some(text))
}

#[cfg(unix)]
fn reject_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let info = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !info.is_file() || info.permissions().mode() & 0o111 != 0 {
        return Err("external workers may not modify executable files".into());
    }
    Ok(())
}

impl ExternalStage {
    fn owns_directory(&self) -> bool {
        let Ok(current) = self.path.symlink_metadata() else {
            return false;
        };
        if !current.is_dir() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            current.dev() == self.identity.dev() && current.ino() == self.identity.ino()
        }
        #[cfg(not(unix))]
        {
            current.created().ok() == self.identity.created().ok()
        }
    }

    pub(super) fn prepare(
        workspace: &Path,
        read_files: &[String],
        approved_targets: Option<&BTreeSet<PathBuf>>,
    ) -> Result<Self, String> {
        if read_files.len() > 64 || approved_targets.is_some_and(|set| set.len() > 16) {
            return Err("too many external worker files".into());
        }
        let root = workspace.canonicalize().map_err(|e| e.to_string())?;
        if root != workspace || !root.is_dir() {
            return Err("external workspace root must remain canonical".into());
        }
        let mut inputs = BTreeMap::<String, Input>::new();
        for name in read_files {
            inputs.entry(relative(Path::new(name))?).or_default();
        }
        for target in approved_targets.into_iter().flatten() {
            let path = target
                .strip_prefix(&root)
                .map_err(|_| "external write target is outside the workspace")?;
            let name = relative(path)?;
            let destination = root.join(&name);
            let parent = destination.parent().expect("relative file");
            if parent.canonicalize().ok().as_deref() != Some(parent) || !parent.is_dir() {
                return Err(format!(
                    "external target needs an existing ordinary parent: {name}"
                ));
            }
            inputs.entry(name).or_default().writable = true;
        }
        let base = std::env::temp_dir()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if base.starts_with(&root) {
            return Err("external worker needs a temporary directory outside the workspace".into());
        }
        let path = base.join(format!("willdeep-stage-{}", uuid::Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(|e| e.to_string())?;
        let identity = path.symlink_metadata().map_err(|e| e.to_string())?;
        let mut stage = Self {
            workspace: root,
            path,
            identity,
            inputs,
        };
        let mut remaining = STAGE_LIMIT;
        for (name, input) in &mut stage.inputs {
            input.original = read(&stage.workspace, name, &mut remaining)?;
            let target = stage.path.join(name);
            fs::create_dir_all(target.parent().expect("relative file"))
                .map_err(|e| e.to_string())?;
            if let Some(text) = &input.original {
                #[cfg(unix)]
                if input.writable {
                    reject_executable(&stage.workspace.join(name))?;
                }
                fs::File::create_new(target)
                    .and_then(|mut file| file.write_all(text.as_bytes()))
                    .map_err(|e| e.to_string())?;
            } else if !input.writable {
                return Err(format!("external read input not found: {name}"));
            }
        }
        Ok(stage)
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn files(&self) -> Vec<String> {
        self.inputs.keys().cloned().collect()
    }

    #[cfg(test)]
    fn write_files(&self) -> Vec<String> {
        self.inputs
            .iter()
            .filter(|(_, input)| input.writable)
            .map(|(name, _)| name.clone())
            .collect()
    }

    // Only traverse declared ancestors. Unknown outputs cannot nominate a
    // destination, including symlinks, nested repositories or leftover logs.
    fn check_tree(&self, dir: &Path) -> Result<(), String> {
        let unsafe_tree = "external worker produced an unexpected file, directory or link";
        if dir.canonicalize().ok().as_deref() != Some(dir) {
            return Err(unsafe_tree.into());
        }
        for item in fs::read_dir(dir).map_err(|_| unsafe_tree)? {
            let item = item.map_err(|_| unsafe_tree)?;
            let path = item.path();
            let name = relative(path.strip_prefix(&self.path).map_err(|_| unsafe_tree)?)?;
            let kind = item.file_type().map_err(|_| unsafe_tree)?;
            let prefix = format!("{name}/");
            if kind.is_dir() && self.inputs.keys().any(|p| p.starts_with(prefix.as_str())) {
                self.check_tree(&path)?;
            } else if !kind.is_file() || !self.inputs.contains_key(&name) {
                return Err(unsafe_tree.into());
            }
        }
        Ok(())
    }

    fn check_inputs(&self) -> Result<(), String> {
        let mut remaining = STAGE_LIMIT;
        for (name, input) in &self.inputs {
            #[cfg(unix)]
            if input.writable && input.original.is_some() {
                reject_executable(&self.workspace.join(name))?;
            }
            if read(&self.workspace, name, &mut remaining)? != input.original {
                return Err(format!(
                    "workspace changed during external execution: {name}"
                ));
            }
        }
        Ok(())
    }

    pub(super) async fn apply(
        &self,
        tools: &ToolRegistry,
        policy_revision: Option<u64>,
        grant: Option<&super::external_policy::ExternalGrant>,
    ) -> Result<Vec<String>, String> {
        if !self.owns_directory() || tools.workspace() != self.workspace {
            return Err("external import directory changed".into());
        }
        self.check_tree(&self.path)?;
        let mut remaining = STAGE_LIMIT;
        let mut changes = Vec::new();
        for (name, input) in &self.inputs {
            let observed = read(&self.path, name, &mut remaining)?;
            #[cfg(unix)]
            if input.writable && observed.is_some() {
                reject_executable(&self.path.join(name))?;
            }
            if observed != input.original {
                if !input.writable {
                    return Err(format!("external worker modified a read-only file: {name}"));
                }
                let text = observed.ok_or("external workers cannot delete files")?;
                changes.push((name.clone(), input.original.clone(), text));
            }
        }
        let check = || {
            self.check_inputs()?;
            if let Some(grant) = grant {
                grant
                    .check(policy_revision)
                    .map_err(|error| error.to_string())?;
            }
            Ok::<(), String>(())
        };
        check()?;
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        tools
            .apply_external_changes(changes, check, policy_revision)
            .await
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ApprovalMode;

    fn fixture() -> (PathBuf, BTreeSet<PathBuf>, ToolRegistry) {
        let path = std::env::temp_dir().join(format!("stage-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(path.join("src")).unwrap();
        let root = path.canonicalize().unwrap();
        fs::write(root.join("src/a"), "before").unwrap();
        fs::write(root.join("src/context"), "input").unwrap();
        fs::write(root.join("unrelated"), "unrelated").unwrap();
        let targets = BTreeSet::from([root.join("src/a"), root.join("src/b")]);
        let tools = ToolRegistry::new(&root, ApprovalMode::WorkspaceAccess)
            .unwrap()
            .with_write_targets(Some(targets.clone()));
        (root, targets, tools)
    }

    #[tokio::test]
    async fn imports_only_host_observed_edits_and_creations_then_cleans_up() {
        let (root, targets, tools) = fixture();
        let stage = ExternalStage::prepare(&root, &["src/context".into()], Some(&targets)).unwrap();
        let path = stage.path().to_owned();
        assert_eq!(stage.files(), ["src/a", "src/b", "src/context"]);
        assert_eq!(stage.write_files(), ["src/a", "src/b"]);
        assert!(!path.join("unrelated").exists());
        assert!(!path.join("src/b").exists());
        assert_eq!(
            fs::read_to_string(path.join("src/context")).unwrap(),
            "input"
        );
        fs::write(path.join("src/a"), "after").unwrap();
        fs::write(path.join("src/b"), "new").unwrap();
        assert_eq!(fs::read_to_string(root.join("src/a")).unwrap(), "before");
        let changed = stage.apply(&tools, None, None).await.unwrap();
        assert_eq!(changed.len(), 2);
        assert_eq!(fs::read_to_string(root.join("src/a")).unwrap(), "after");
        assert_eq!(fs::read_to_string(root.join("src/b")).unwrap(), "new");
        assert!(stage.apply(&tools, None, None).await.is_err());
        drop(stage);
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn edit_only_worker_cannot_create_or_use_a_revoked_external_grant() {
        use crate::subagent::external_policy::ExternalGrant;
        use crate::subagent::{
            DelegationIntent, DelegationMode, steer_external_workers, with_external_intent,
        };
        let (root, targets, tools) = fixture();
        let tools = tools.with_allowed_tools(["edit_file".to_owned()]);
        let stage = ExternalStage::prepare(&root, &[], Some(&targets)).unwrap();
        fs::write(stage.path().join("src/a"), "after").unwrap();
        fs::write(stage.path().join("src/b"), "new").unwrap();
        assert!(stage.apply(&tools, None, None).await.is_err());
        fs::remove_file(stage.path().join("src/b")).unwrap();
        with_external_intent(Some(DelegationIntent::parse("允许 Codex")), async {
            let grant = ExternalGrant::capture("codex", DelegationMode::Ask, None);
            steer_external_workers("禁止使用 Codex");
            assert!(stage.apply(&tools, None, Some(&grant)).await.is_err());
        })
        .await;
        assert_eq!(fs::read_to_string(root.join("src/a")).unwrap(), "before");
        stage.apply(&tools, None, None).await.unwrap();
        assert_eq!(fs::read_to_string(root.join("src/a")).unwrap(), "after");
        assert!(!root.join("src/b").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn checks_the_entire_packet_and_policy_before_import() {
        let (root, targets, tools) = fixture();
        for bad in ["extra", "src/context"] {
            let stage =
                ExternalStage::prepare(&root, &["src/context".into()], Some(&targets)).unwrap();
            fs::write(stage.path().join("src/b"), "new").unwrap();
            fs::write(stage.path().join(bad), "unexpected").unwrap();
            assert!(stage.apply(&tools, None, None).await.is_err());
        }
        let stage = ExternalStage::prepare(&root, &["src/context".into()], Some(&targets)).unwrap();
        fs::write(stage.path().join("src/b"), "new").unwrap();
        let no_scope = ToolRegistry::new(&root, ApprovalMode::FullAccess).unwrap();
        assert!(stage.apply(&no_scope, None, None).await.is_err());
        let policy = crate::SharedApprovalMode::new(ApprovalMode::WorkspaceAccess);
        let revision = Some(policy.revision());
        let revoked = ToolRegistry::new(&root, ApprovalMode::WorkspaceAccess)
            .unwrap()
            .with_write_targets(Some(targets.clone()))
            .with_parent_approval_mode(policy.clone());
        policy.revoke_task_grants();
        assert!(stage.apply(&revoked, revision, None).await.is_err());
        let read_only = ToolRegistry::new(&root, ApprovalMode::ReadOnly)
            .unwrap()
            .with_write_targets(Some(targets));
        assert!(stage.apply(&read_only, None, None).await.is_err());
        fs::write(root.join("src/context"), "concurrent edit").unwrap();
        assert!(stage.apply(&tools, None, None).await.is_err());
        assert!(!root.join("src/b").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_non_text_oversized_secret_or_unconfined_inputs() {
        let (root, _, _) = fixture();
        fs::write(root.join("private.pem"), "key").unwrap();
        fs::write(root.join(".env"), "secret").unwrap();
        fs::write(root.join("blob"), [1, 0]).unwrap();
        fs::write(root.join("big"), vec![b'X'; FILE_LIMIT + 1]).unwrap();
        for name in [
            "../escape",
            "/absolute",
            ".git/config",
            ".env",
            "private.pem",
            "blob",
            "big",
            "src",
        ] {
            assert!(ExternalStage::prepare(&root, &[name.into()], None).is_err());
        }
        let protected = BTreeSet::from([root.join(".git")]);
        assert!(ExternalStage::prepare(&root, &[], Some(&protected)).is_err());
        let outside = BTreeSet::from([root.join("../outside")]);
        assert!(ExternalStage::prepare(&root, &[], Some(&outside)).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_linked_inputs_outputs_and_swapped_destinations() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (root, targets, tools) = fixture();
        symlink(root.join("src"), root.join("link")).unwrap();
        fs::hard_link(root.join("unrelated"), root.join("alias")).unwrap();
        for name in ["link/context", "alias"] {
            assert!(ExternalStage::prepare(&root, &[name.into()], None).is_err());
        }
        let stage = ExternalStage::prepare(&root, &[], Some(&targets)).unwrap();
        symlink(root.join("unrelated"), stage.path().join("src/b")).unwrap();
        assert!(stage.apply(&tools, None, None).await.is_err());
        fs::remove_file(stage.path().join("src/b")).unwrap();
        fs::write(stage.path().join("src/b"), "new").unwrap();
        fs::set_permissions(
            stage.path().join("src/b"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        assert!(stage.apply(&tools, None, None).await.is_err());
        fs::set_permissions(
            stage.path().join("src/b"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        symlink(root.join("unrelated"), root.join("src/b")).unwrap();
        assert!(stage.apply(&tools, None, None).await.is_err());
        assert_eq!(
            fs::read_to_string(root.join("unrelated")).unwrap(),
            "unrelated"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
