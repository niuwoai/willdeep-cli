//! Run-local grants. The scope lives on the agent future, never in a shared
//! registry, checkpoint, or always-allow file. A dropped future releases it.
use super::*;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type Slots = HashMap<[u8; 32], Arc<AsyncMutex<bool>>>;
const MAX_SLOTS: usize = 64;

struct TaskApprovals {
    // Registry identity, held for the lifetime of the scope. The context
    // string itself can change and is never used as authorization.
    owner: Arc<Mutex<String>>,
    slots: RefCell<Slots>,
}

tokio::task_local! {
    static GRANTS: TaskApprovals;
}

/// Same-key callers share a single prompt only if the user explicitly grants
/// the task. Once and deny decisions never authorize a second execution.
pub(super) struct TaskGrant {
    revision: u64,
    slot: OwnedMutexGuard<bool>,
}

impl TaskGrant {
    pub(super) fn allowed(&self) -> bool {
        *self.slot
    }

    fn validate(&self, tools: &ToolRegistry) -> Result<(), ToolError> {
        if self.revision != tools.approval_mode.revision()
            || tools.approval_mode() != ApprovalMode::Smart
        {
            return Err(ToolError::ApprovalDenied(
                "Task approval expired after a policy change.".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn allow(&mut self, tools: &ToolRegistry) -> Result<(), ToolError> {
        self.validate(tools)?;
        *self.slot = true;
        Ok(())
    }
}

// This is a narrow subset of already rememberable shell actions. Do not
// accept general scripts, package installs, user-defined targets, shell
// expansion, arbitrary runner flags, or absolute and parent paths.
fn local_check(command: &str) -> bool {
    if command.len() > 1024
        || !command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ./_-".contains(&b))
        || command.contains("..")
        || command.contains("//")
        || command
            .split_ascii_whitespace()
            .any(|word| word.starts_with('/'))
        || child_command_is_sensitive(command)
        || contains_sensitive_command(command)
        || crate::safety::reaches_outside_workspace(command)
        || command_signature(command).is_none()
    {
        return false;
    }
    let words = command.split_ascii_whitespace().collect::<Vec<_>>();
    match words.as_slice() {
        ["npm" | "yarn" | "pnpm", "test"]
        | [
            "npm" | "yarn" | "pnpm",
            "run",
            "test" | "lint" | "build" | "typecheck",
        ]
        | ["swift", "test" | "build"] => true,
        ["pytest", rest @ ..] | ["python" | "python3", "-m", "pytest" | "unittest", rest @ ..] => {
            rest.iter().all(|arg| {
                matches!(*arg, "-q" | "-x" | "-v" | "-vv")
                    || (!crate::judge::key_looks_sensitive(arg)
                        && (arg.starts_with("tests/") || arg.starts_with("test_")))
            })
        }
        _ => false,
    }
}

impl ToolRegistry {
    pub(crate) async fn with_task_approvals<F: Future>(&self, run: F) -> F::Output {
        let scope = TaskApprovals {
            owner: self.task_context.clone(),
            slots: RefCell::new(HashMap::new()),
        };
        GRANTS.scope(scope, run).await
    }

    async fn task_grant(
        &self,
        args: &CommandArgs,
        cwd: &Path,
        background: bool,
    ) -> Option<TaskGrant> {
        let revision = self.approval_mode.revision();
        if self.approval_mode() != ApprovalMode::Smart
            || self.parent_approval_mode.is_some()
            || self.reviewed_subagent_shell
            || self.command_allowlist.is_some()
            || self.write_targets.is_some()
            || self.read_only_git_shell
            || args.network.unwrap_or(false)
            || args.preview
            || args.run_in_background.unwrap_or(false)
            || background
            || !self.sandbox.policy.is_enforcing()
            || !local_check(&args.command)
            || !cwd.starts_with(&self.workspace)
        {
            return None;
        }
        let mut digest = Sha256::new();
        for value in [
            self.workspace.as_os_str().as_encoded_bytes(),
            cwd.as_os_str().as_encoded_bytes(),
            args.command.as_bytes(),
            self.session_id.as_deref().unwrap_or_default().as_bytes(),
        ] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
        digest.update(revision.to_be_bytes());
        digest.update([u8::from(args.timeout_seconds.is_some())]);
        digest.update(args.timeout_seconds.unwrap_or_default().to_be_bytes());
        let key = digest.finalize().into();
        let slot = GRANTS
            .try_with(|grants| {
                if !Arc::ptr_eq(&grants.owner, &self.task_context) {
                    return None;
                }
                let mut grants = grants.slots.borrow_mut();
                if grants.len() >= MAX_SLOTS && !grants.contains_key(&key) {
                    return None;
                }
                Some(grants.entry(key).or_default().clone())
            })
            .ok()??;
        Some(TaskGrant {
            revision,
            slot: slot.lock_owned().await,
        })
    }

    pub(super) async fn gate_run_command(
        &self,
        args: &CommandArgs,
        description: &str,
        cwd: &Path,
        background: bool,
    ) -> Result<SandboxSpec, ToolError> {
        let mut grant = if crate::sandbox::available() {
            self.task_grant(args, cwd, background).await
        } else {
            None
        };
        if let Some(grant) = &grant {
            grant.validate(self)?;
        }
        self.gate_scoped_command(&args.command, description, cwd, grant.as_mut())
            .await?;
        let mut sandbox = self.effective_sandbox();
        if let Some(grant) = grant.filter(|grant| grant.allowed()) {
            grant.validate(self)?;
            sandbox = sandbox.with_network(crate::sandbox::NetworkPolicy::Deny);
            if sandbox.allows_network() {
                return Err(ToolError::ApprovalDenied(
                    "Task approval requires an offline sandbox.".into(),
                ));
            }
        }
        Ok(sandbox)
    }
}

#[cfg(test)]
mod tests;
