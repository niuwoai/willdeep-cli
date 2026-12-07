//! In-memory rotation per role and ordered candidate list. Callers hold the admission lock from selection
//! through acceptance; rejected dispatches leave the cursor untouched.
use super::*;
use crate::subagent::{ModelSelection, validate_models};
use ring::rand::{SecureRandom, SystemRandom};

#[derive(Default)]
pub(super) struct ModelRotation {
    cursors: BTreeMap<(String, Vec<String>), usize>,
}

impl ModelRotation {
    pub(super) fn choose(&self, profile: &SubagentProfile) -> Result<String, AgentError> {
        validate_models(&profile.models).map_err(AgentError::Subagent)?;
        let count = profile.models.len();
        if count == 0 {
            return Err(AgentError::Subagent(
                "cannot select from an empty model list".into(),
            ));
        }
        let index = match profile.model_selection {
            ModelSelection::RoundRobin => {
                self.cursors
                    .get(&(profile.id.clone(), profile.models.clone()))
                    .copied()
                    .unwrap_or(0)
                    % count
            }
            ModelSelection::Random => uniform_index(count)?,
        };
        Ok(profile.models[index].clone())
    }

    pub(super) fn accept(&mut self, profile: &SubagentProfile) {
        if profile.model_selection == ModelSelection::RoundRobin {
            let cursor = self
                .cursors
                .entry((profile.id.clone(), profile.models.clone()))
                .or_default();
            *cursor = (*cursor + 1) % profile.models.len();
        }
    }
}

/// An unsuccessful final queue reservation must not leave a frozen selection
/// behind. Remove only our exact payload, and retain anything durably accepted.
pub(super) struct PendingSelection {
    home: PathBuf,
    background: Arc<BackgroundTaskRegistry>,
    request_id: uuid::Uuid,
    record: super::super::dispatch_store::DispatchRecord,
    accepted: bool,
}

impl PendingSelection {
    pub(super) fn new(
        home: PathBuf,
        background: Arc<BackgroundTaskRegistry>,
        request_id: uuid::Uuid,
        record: super::super::dispatch_store::DispatchRecord,
    ) -> Self {
        Self {
            home,
            background,
            request_id,
            record,
            accepted: false,
        }
    }

    pub(super) fn accept(&mut self) {
        self.accepted = true;
    }
}

impl Drop for PendingSelection {
    fn drop(&mut self) {
        if self.accepted || self.background.task_for_agent(self.record.id).is_some() {
            return;
        }
        if let Some(store) = self.background.agent_run_store() {
            match store.get(self.request_id) {
                Ok(Some(_)) => return,
                Ok(None) => {}
                Err(error) => {
                    eprintln!("warning: subagent_selection_rollback_check_failed error={error}");
                    return;
                }
            }
        }
        if let Err(error) =
            super::super::dispatch_store::discard_unaccepted(&self.home, &self.record)
        {
            eprintln!("warning: subagent_selection_rollback_failed error={error}");
        }
    }
}

fn uniform_index(count: usize) -> Result<usize, AgentError> {
    let bound = count as u64;
    let limit = u64::MAX - u64::MAX % bound;
    loop {
        let mut bytes = [0; 8];
        SystemRandom::new().fill(&mut bytes).map_err(|_| {
            AgentError::Subagent("cannot select subagent model: OS randomness unavailable".into())
        })?;
        let value = u64::from_ne_bytes(bytes);
        if value < limit {
            return Ok((value % bound) as usize);
        }
    }
}
