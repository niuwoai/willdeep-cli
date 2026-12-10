use crate::provider::{
    ModelPolicyContext, Provider, ProviderError, ProviderEvent, ProviderEventSink, ProviderIdentity,
};
use crate::types::{Completion, Message, ToolDefinition, Usage};

const ROOT_FINISH_DENOMINATOR: u64 = 4;
const PROTOCOL_OVERHEAD_TOKENS: u64 = 4096;
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    used: u64,
    reported: u64,
    uncertain: u64,
    reserved: u64,
    draining: bool,
}
/// One admission pool shared by root, workers and auxiliary requests.
pub(super) struct SharedBudget {
    limit: u64,
    state: Mutex<State>,
}
impl SharedBudget {
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            state: Mutex::new(State::default()),
        }
    }
    pub fn limit(&self) -> u64 {
        self.limit
    }
    pub fn finishing(&self) -> bool {
        let s = self.state.lock().expect("budget lock");
        s.draining
            || s.used.saturating_add(s.reserved)
                >= self.limit - self.limit.div_ceil(ROOT_FINISH_DENOMINATOR)
    }
    pub fn context(&self) -> String {
        let s = self.state.lock().expect("budget lock");
        let remaining = self.limit.saturating_sub(s.used.saturating_add(s.reserved));
        format!(
            "[shared-budget] limit={} reported={} uncertain-held={} in-flight-reserved={} available={} root-finish-reserve={}. Main, workers and auxiliary calls share this pool; held tokens are conservative reservations, not reported billing.",
            self.limit,
            s.reported,
            s.uncertain,
            s.reserved,
            remaining,
            self.limit.div_ceil(ROOT_FINISH_DENOMINATOR)
        )
    }
    fn reserve(self: &Arc<Self>, amount: u64, worker: bool) -> Result<Reservation, ProviderError> {
        let mut s = self.state.lock().expect("budget lock");
        let ceiling = if worker {
            self.limit - self.limit.div_ceil(ROOT_FINISH_DENOMINATOR)
        } else {
            self.limit
        };
        if (worker && s.draining)
            || s.used.saturating_add(s.reserved).saturating_add(amount) > ceiling
        {
            if worker {
                s.draining = true;
            }
            return Err(ProviderError::SharedBudgetExceeded);
        }
        s.reserved = s.reserved.saturating_add(amount);
        Ok(Reservation {
            budget: self.clone(),
            amount,
            settled: false,
        })
    }
}
struct Reservation {
    budget: Arc<SharedBudget>,
    amount: u64,
    settled: bool,
}
impl Reservation {
    fn settle(&mut self, usage: Option<&Usage>) {
        let mut s = self.budget.state.lock().expect("budget lock");
        s.reserved = s.reserved.saturating_sub(self.amount);
        match usage {
            Some(u)
                if u.total_tokens.is_some()
                    || (u.input_tokens.is_some() && u.output_tokens.is_some()) =>
            {
                s.used = s.used.saturating_add(u.billable_tokens());
                s.reported = s.reported.saturating_add(u.billable_tokens());
            }
            // A cancelled/failed call may still be running upstream. Keep its entire
            // worst-case reservation charged; never make uncertain tokens available again.
            _ => {
                s.used = s.used.saturating_add(self.amount);
                s.uncertain = s.uncertain.saturating_add(self.amount);
            }
        }
        self.settled = true;
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.settled {
            self.settle(None);
        }
    }
}
pub(super) struct BudgetedProvider {
    pub inner: Arc<dyn Provider>,
    pub budget: Arc<SharedBudget>,
    pub worker: bool,
}
struct Tap<'a> {
    inner: &'a dyn ProviderEventSink,
    usage: Mutex<Option<Usage>>,
}
#[async_trait]
impl ProviderEventSink for Tap<'_> {
    async fn emit(&self, event: ProviderEvent) {
        if let ProviderEvent::Usage(u) = &event {
            *self.usage.lock().expect("usage lock") = Some(u.clone());
        }
        self.inner.emit(event).await;
    }
}
impl BudgetedProvider {
    fn wrap(&self, inner: Arc<dyn Provider>) -> Arc<dyn Provider> {
        Arc::new(Self {
            inner,
            budget: self.budget.clone(),
            worker: self.worker,
        })
    }

    fn reported(result: &Result<Completion, ProviderError>) -> Option<&Usage> {
        match result {
            Ok(completion) => completion.usage.as_ref(),
            Err(ProviderError::StreamInterrupted { partial, .. }) => partial.usage.as_ref(),
            Err(_) => None,
        }
    }
    fn request(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Reservation, ProviderError> {
        // Bytes deliberately overestimate ordinary text tokens. Include tool schemas,
        // protocol overhead and the provider's configured maximum output, not only usage
        // from completed calls. Provider-side hidden/image accounting remains observable.
        let input = serde_json::to_vec(&(messages, tools))
            .map_err(|e| ProviderError::InvalidResponse(e.to_string()))?
            .len() as u64;
        self.budget.reserve(
            input
                .saturating_add(PROTOCOL_OVERHEAD_TOKENS)
                .saturating_add(self.inner.output_token_limit()),
            self.worker,
        )
    }
}
#[async_trait]
impl Provider for BudgetedProvider {
    fn policy_context(&self) -> Option<ModelPolicyContext> {
        self.inner.policy_context()
    }
    fn with_policy_context(
        &self,
        context: ModelPolicyContext,
    ) -> Result<Arc<dyn Provider>, ProviderError> {
        Ok(self.wrap(self.inner.with_policy_context(context)?))
    }
    fn request_snapshot(&self) -> Option<Arc<dyn Provider>> {
        self.inner.request_snapshot().map(|inner| self.wrap(inner))
    }
    fn ledger_identity(&self) -> Option<ProviderIdentity> {
        self.inner.ledger_identity()
    }
    fn max_output_tokens(&self) -> Option<u32> {
        self.inner.max_output_tokens()
    }
    fn output_token_limit(&self) -> u64 {
        self.inner.output_token_limit()
    }
    fn with_model(&self, model: &str) -> Result<Arc<dyn Provider>, ProviderError> {
        Ok(self.wrap(self.inner.with_model(model)?))
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let mut reservation = self.request(messages, tools)?;
        let result = self.inner.complete(messages, tools).await;
        reservation.settle(Self::reported(&result));
        result
    }
    async fn complete_with_events(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        events: &dyn ProviderEventSink,
    ) -> Result<Completion, ProviderError> {
        let mut reservation = self.request(messages, tools)?;
        let tap = Tap {
            inner: events,
            usage: Mutex::new(None),
        };
        let result = self.inner.complete_with_events(messages, tools, &tap).await;
        let streamed = tap.usage.lock().expect("usage lock").clone();
        reservation.settle(Self::reported(&result).or(streamed.as_ref()));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgeted_provider_forwards_capacity_limit() {
        struct Fixed;
        #[async_trait]
        impl Provider for Fixed {
            fn max_output_tokens(&self) -> Option<u32> {
                Some(1234)
            }
            async fn complete(
                &self,
                _: &[Message],
                _: &[ToolDefinition],
            ) -> Result<Completion, ProviderError> {
                unreachable!()
            }
        }
        let provider = BudgetedProvider {
            inner: Arc::new(Fixed),
            budget: Arc::new(SharedBudget::new(10_000)),
            worker: false,
        };
        assert_eq!(provider.max_output_tokens(), Some(1234));
        assert_eq!(provider.output_token_limit(), 1234);
    }
    fn usage(n: u64) -> Usage {
        Usage {
            total_tokens: Some(n),
            ..Usage::default()
        }
    }
    #[test]
    fn concurrent_workers_cannot_reserve_the_same_balance() {
        let b = Arc::new(SharedBudget::new(100));
        let mut a = b.reserve(50, true).unwrap();
        assert!(b.reserve(30, true).is_err());
        a.settle(Some(&usage(20)));
        // A rejected worker request starts finishing; root can use the balance.
        b.reserve(50, false).unwrap().settle(Some(&usage(50)));
    }
    #[test]
    fn workers_leave_root_finish_allowance() {
        let b = Arc::new(SharedBudget::new(100));
        b.reserve(75, true).unwrap().settle(Some(&usage(75)));
        assert!(b.finishing());
        assert!(b.reserve(1, true).is_err());
        assert!(b.reserve(25, false).is_ok());
    }

    #[test]
    fn simultaneous_workers_hold_their_reservations_until_both_have_attempted_admission() {
        let budget = Arc::new(SharedBudget::new(100));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let admitted = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let budget = budget.clone();
                    let barrier = barrier.clone();
                    scope.spawn(move || {
                        let reservation = budget.reserve(50, true);
                        barrier.wait();
                        match reservation {
                            Ok(mut r) => {
                                r.settle(Some(&usage(25)));
                                1
                            }
                            Err(_) => 0,
                        }
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(admitted, 1);
    }

    #[tokio::test]
    async fn root_admission_denial_returns_partial_outcome_without_dispatch() {
        struct NeverDispatched;
        #[async_trait]
        impl Provider for NeverDispatched {
            async fn complete(
                &self,
                _: &[Message],
                _: &[ToolDefinition],
            ) -> Result<Completion, ProviderError> {
                panic!("budget-denied requests must not dispatch");
            }
        }
        let root =
            std::env::temp_dir().join(format!("root-budget-denial-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let scope = crate::usage_ledger::UsageLedgerScope::new(
            crate::usage_ledger::UsageLedgerSink::spawn(root.join("usage")),
            crate::usage_ledger::UsageLedgerContext::new(
                crate::usage_ledger::ClientKind::Cli,
                crate::usage_ledger::Execution::InProcess,
            ),
        );
        let agent = crate::Agent::new(
            Arc::new(NeverDispatched),
            crate::ToolRegistry::new(&root, crate::ApprovalMode::ReadOnly).unwrap(),
            crate::AgentConfig {
                max_turns: 1,
                system_prompt: String::new(),
                context_window: 32_000,
                token_budget: Some(1000),
            },
        )
        .with_usage_ledger(scope);
        let outcome = agent.run("preserve this task").await.unwrap();
        assert_eq!(outcome.stop_reason, crate::AgentStopReason::BudgetLimited);
        assert!(!outcome.stop_reason.is_complete());
        assert!(
            outcome
                .messages
                .iter()
                .any(|m| m.content == "preserve this task")
        );
        drop(agent);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cancelled_unknown_call_keeps_its_full_reservation_charged() {
        let b = Arc::new(SharedBudget::new(100));
        drop(b.reserve(20, false).unwrap());
        assert!(b.reserve(81, false).is_err());
        b.reserve(80, false).unwrap().settle(Some(&usage(80)));
    }

    #[tokio::test]
    async fn auxiliary_created_before_configuration_shares_worker_balance_and_root_reserve() {
        struct Billed;
        #[async_trait]
        impl Provider for Billed {
            fn output_token_limit(&self) -> u64 {
                1
            }
            async fn complete(
                &self,
                _: &[Message],
                _: &[ToolDefinition],
            ) -> Result<Completion, ProviderError> {
                Ok(Completion {
                    reasoning: None,
                    content: "done".into(),
                    tool_calls: Vec::new(),
                    finish_reason: Some("stop".into()),
                    usage: Some(usage(3500)),
                })
            }
        }
        let home = std::env::temp_dir().join(format!("budget-ledger-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let scope = crate::usage_ledger::UsageLedgerScope::new(
            crate::usage_ledger::shared_sink(&home),
            crate::usage_ledger::UsageLedgerContext::new(
                crate::usage_ledger::ClientKind::Cli,
                crate::usage_ledger::Execution::InProcess,
            ),
        );
        let auxiliary = scope.auxiliary(Arc::new(Billed));
        scope.configure_budget(Some(10_000));
        auxiliary.complete(&[], &[]).await.unwrap();
        let child = scope.for_subagent(uuid::Uuid::new_v4());
        child.configure_budget(Some(1)); // Never replace the root pool.
        assert!(matches!(
            child
                .budgeted(Arc::new(Billed), false)
                .complete(&[], &[])
                .await,
            Err(ProviderError::SharedBudgetExceeded)
        ));
        assert!(scope.finishing());
        scope
            .budgeted(Arc::new(Billed), false)
            .complete(&[], &[])
            .await
            .unwrap();
        assert!(matches!(
            auxiliary.complete(&[], &[]).await,
            Err(ProviderError::SharedBudgetExceeded)
        ));
        let _ = std::fs::remove_dir_all(home);
    }
}
