//! Run-local grants. The scope lives on the agent future, never in a shared
//! registry, checkpoint, or always-allow file. A dropped future releases it.
use super::*;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

mod package;
use package::Check;

type Slots = HashMap<[u8; 32], Arc<AsyncMutex<Permission>>>;
const MAX_SLOTS: usize = 64;

#[derive(Default)]
enum Permission {
    #[default]
    Fresh,
    Approved(Check),
    Revoked,
}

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
    check: Check,
    slot: OwnedMutexGuard<Permission>,
}

impl TaskGrant {
    pub(super) fn allowed(&self) -> bool {
        matches!(&*self.slot, Permission::Approved(check) if check == &self.check)
    }

    pub(super) fn revoked(&self) -> bool {
        matches!(*self.slot, Permission::Revoked)
    }

    pub(super) fn can_offer(&self) -> bool {
        self.check != Check::Unverified
    }

    pub(super) fn review_note(&self) -> Option<String> {
        self.check.review_note(self.revoked())
    }

    fn validate_policy(&self, tools: &ToolRegistry) -> Result<(), ToolError> {
        if self.revision != tools.approval_mode.revision()
            || tools.approval_mode() != ApprovalMode::Smart
        {
            return Err(ToolError::ApprovalDenied(
                "Task approval expired after a policy change.".into(),
            ));
        }
        Ok(())
    }

    fn validate(&mut self, tools: &ToolRegistry) -> Result<(), ToolError> {
        self.validate_policy(tools)?;
        if !self.check.current(&tools.workspace) {
            *self.slot = Permission::Revoked;
            return Err(ToolError::ApprovalDenied(
                "package.json changed during approval. Review the current scripts before retrying."
                    .into(),
            ));
        }
        Ok(())
    }

    pub(super) fn allow(&mut self, tools: &ToolRegistry) -> Result<(), ToolError> {
        if !self.can_offer() {
            return Err(ToolError::ApprovalDenied(
                "Cannot bind task approval to the local package scripts.".into(),
            ));
        }
        self.validate(tools)?;
        *self.slot = Permission::Approved(self.check.clone());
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
        // Keep one slot per command, even across script edits. Including the
        // digest in the key would resurrect old grants after a revert. Read
        // after the lock so a queued caller sees changes during the prompt.
        let mut slot = slot.lock_owned().await;
        let check = Check::capture(&self.workspace, cwd, &args.command);
        if matches!(&*slot, Permission::Approved(previous) if previous != &check) {
            *slot = Permission::Revoked;
        }
        Some(TaskGrant {
            revision,
            check,
            slot,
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
            grant.validate_policy(self)?;
        }
        self.gate_scoped_command(&args.command, description, cwd, grant.as_mut())
            .await?;
        let mut sandbox = self.effective_sandbox();
        if let Some(grant) = &mut grant {
            // Human and judge review may both suspend for a long time.
            grant.validate(self)?;
        }
        if grant.is_some_and(|grant| grant.allowed()) {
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
