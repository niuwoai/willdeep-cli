//! Runtime-managed MuseTerm terminal control lease renewal and safe recovery.
//!
//! Keeps an already-authorized MuseTerm tab lease alive during long commands,
//! read-only waits and model reasoning without sending PTY keys or spamming
//! chat history. When a lease naturally expires without human intervention,
//! attempts at most one atomic `resume_tab_control` on the exact same MCP
//! connection, task scope and lease instance — never falling back to
//! unconditional `takeover_tab`, and never replaying blocked terminal input.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::mcp::McpRegistry;
use crate::tools::approval::{ApprovalMode, SharedApprovalMode};

const DEFAULT_RENEW_INTERVAL: Duration = Duration::from_secs(60);
const MIN_RENEW_INTERVAL: Duration = Duration::from_secs(10);
const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MAX_AUDIT_EVENTS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseAuditEvent {
    pub tab_id: String,
    pub action: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LeaseState {
    Active,
    Lost { reason: String },
    Released,
}

struct TrackedLease {
    scope_id: uuid::Uuid,
    server: String,
    connection_id: usize,
    tab_id: String,
    lease_id: Option<String>,
    expires_at: Option<SystemTime>,
    state: LeaseState,
    recovery_attempted: bool,
    renew_abort: Option<AbortHandle>,
}

struct ManagerState {
    active_scope: Option<uuid::Uuid>,
    last_activity: Instant,
    leases: BTreeMap<(String, String), TrackedLease>,
    audit: Vec<LeaseAuditEvent>,
}

#[derive(Clone)]
pub(crate) struct LeaseManager {
    state: Arc<Mutex<ManagerState>>,
    renew_interval: Duration,
    stall_timeout: Duration,
}

impl Default for LeaseManager {
    fn default() -> Self {
        Self::with_timings(DEFAULT_RENEW_INTERVAL, DEFAULT_STALL_TIMEOUT)
    }
}

impl LeaseManager {
    pub(crate) fn with_timings(renew_interval: Duration, stall_timeout: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(ManagerState {
                active_scope: None,
                last_activity: Instant::now(),
                leases: BTreeMap::new(),
                audit: Vec::new(),
            })),
            renew_interval,
            stall_timeout,
        }
    }

    pub(crate) fn note_activity(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.last_activity = Instant::now();
        }
    }

    pub(crate) fn begin_scope(&self) -> uuid::Uuid {
        let scope_id = uuid::Uuid::new_v4();
        if let Ok(mut state) = self.state.lock() {
            state.active_scope = Some(scope_id);
            state.last_activity = Instant::now();
        }
        scope_id
    }

    /// Stop all renewal tasks for `scope_id` and return `(server, tab_id, connection_id)`
    /// for leases still actively owned by this exact scope so the caller can release ONLY
    /// what this task still holds.
    pub(crate) fn take_active_for_scope(
        &self,
        scope_id: uuid::Uuid,
        reason: &str,
    ) -> Vec<(String, String, usize)> {
        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };
        if state.active_scope == Some(scope_id) {
            state.active_scope = None;
        }
        let mut owned = Vec::new();
        let keys: Vec<(String, String)> = state
            .leases
            .iter()
            .filter(|(_, lease)| lease.scope_id == scope_id)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(mut lease) = state.leases.remove(&key) {
                if let Some(handle) = lease.renew_abort.take() {
                    handle.abort();
                }
                if matches!(lease.state, LeaseState::Active) {
                    push_audit(&mut state.audit, &lease.tab_id, "stop", reason);
                    owned.push((lease.server, lease.tab_id, lease.connection_id));
                }
            }
        }
        owned
    }

    pub(crate) async fn finish_scope(
        &self,
        scope_id: uuid::Uuid,
        mcp: &Arc<McpRegistry>,
        allowlist: Option<&Arc<BTreeSet<String>>>,
        reason: &str,
    ) {
        let owned = self.take_active_for_scope(scope_id, reason);
        for (server, tab_id, connection_id) in owned {
            release_if_same_connection(mcp, allowlist, &server, &tab_id, connection_id).await;
        }
    }

    #[cfg(test)]
    pub(crate) fn audit_events(&self) -> Vec<LeaseAuditEvent> {
        self.state
            .lock()
            .map(|state| state.audit.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn has_active_lease(&self, server: &str, tab_id: &str) -> bool {
        let key = lease_key(server, tab_id);
        self.state
            .lock()
            .ok()
            .and_then(|state| {
                state
                    .leases
                    .get(&key)
                    .map(|l| matches!(l.state, LeaseState::Active))
            })
            .unwrap_or(false)
    }

    /// Observe the outcome of an MCP tool call and update lease state, spawn
    /// background renewal on takeover/resume, or perform a single atomic
    /// `resume_tab_control` (without replaying input) when natural expiry is
    /// safely confirmed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn handle_mcp_result(
        &self,
        mcp: &Arc<McpRegistry>,
        allowlist: Option<&Arc<BTreeSet<String>>>,
        approval_mode: &SharedApprovalMode,
        parent_approval_mode: Option<&SharedApprovalMode>,
        delegation_read_only: bool,
        tool_name: &str,
        arguments: &Value,
        raw_output: String,
    ) -> String {
        self.note_activity();
        let Some((server, remote_name, connection_id)) = mcp.tool_route(tool_name) else {
            return raw_output;
        };
        if !is_museterm_control_tool(&remote_name) {
            return raw_output;
        }
        let Some(tab_id) = extract_tab_id(arguments) else {
            return raw_output;
        };
        let parsed = parse_control_response(&raw_output);
        match remote_name.as_str() {
            "takeover_tab" | "resume_tab_control" => {
                if parsed.ok {
                    self.record_active_and_spawn_renewer(
                        mcp.clone(),
                        allowlist.cloned(),
                        approval_mode.clone(),
                        parent_approval_mode.cloned(),
                        delegation_read_only,
                        server,
                        connection_id,
                        tab_id,
                        parsed.lease_id,
                        parsed.expires_at,
                    );
                } else {
                    self.mark_lost(
                        &server,
                        &tab_id,
                        parsed
                            .resume_denied_reason
                            .as_deref()
                            .or(parsed.release_reason.as_deref())
                            .unwrap_or("control_rejected"),
                    );
                }
                raw_output
            }
            "renew_tab_control" => {
                if parsed.ok {
                    self.record_active_and_spawn_renewer(
                        mcp.clone(),
                        allowlist.cloned(),
                        approval_mode.clone(),
                        parent_approval_mode.cloned(),
                        delegation_read_only,
                        server,
                        connection_id,
                        tab_id,
                        parsed.lease_id,
                        parsed.expires_at,
                    );
                    return raw_output;
                }
                if let Some(resumed) = self
                    .maybe_auto_resume(
                        mcp,
                        allowlist,
                        approval_mode,
                        parent_approval_mode,
                        delegation_read_only,
                        &server,
                        connection_id,
                        &tab_id,
                        &parsed,
                        false,
                    )
                    .await
                {
                    return resumed;
                }
                raw_output
            }
            "release_tab" => {
                self.mark_released(&server, &tab_id, "explicit_release");
                raw_output
            }
            "send_text" | "send_key" | "send_mouse" | "input" | "secret_run_in_tab" => {
                if parsed.ok {
                    // Successful input refreshes the host's 120s timer; keep metadata fresh.
                    self.refresh_lease_metadata(
                        &server,
                        &tab_id,
                        connection_id,
                        parsed.lease_id,
                        parsed.expires_at,
                    );
                    return raw_output;
                }
                if let Some(enriched) = enrich_secret_rejection_if_applicable(
                    mcp,
                    allowlist.map(Arc::as_ref),
                    tool_name,
                    &raw_output,
                ) {
                    return enriched;
                }
                if let Some(resumed) = self
                    .maybe_auto_resume(
                        mcp,
                        allowlist,
                        approval_mode,
                        parent_approval_mode,
                        delegation_read_only,
                        &server,
                        connection_id,
                        &tab_id,
                        &parsed,
                        true,
                    )
                    .await
                {
                    return resumed;
                }
                raw_output
            }
            _ => raw_output,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_active_and_spawn_renewer(
        &self,
        mcp: Arc<McpRegistry>,
        allowlist: Option<Arc<BTreeSet<String>>>,
        approval_mode: SharedApprovalMode,
        parent_approval_mode: Option<SharedApprovalMode>,
        delegation_read_only: bool,
        server: String,
        connection_id: usize,
        tab_id: String,
        lease_id: Option<String>,
        expires_at: Option<SystemTime>,
    ) {
        let key = lease_key(&server, &tab_id);
        let scope_id = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let scope_id = state.active_scope.unwrap_or_else(|| {
                let id = uuid::Uuid::new_v4();
                state.active_scope = Some(id);
                id
            });
            state.last_activity = Instant::now();
            if let Some(existing) = state.leases.get_mut(&key)
                && let Some(handle) = existing.renew_abort.take()
            {
                handle.abort();
            }
            state.leases.insert(
                key.clone(),
                TrackedLease {
                    scope_id,
                    server: server.clone(),
                    connection_id,
                    tab_id: tab_id.clone(),
                    lease_id: lease_id.clone(),
                    expires_at,
                    state: LeaseState::Active,
                    recovery_attempted: false,
                    renew_abort: None,
                },
            );
            scope_id
        };

        let Some(renew_tool) = mcp.tool_name_for(&server, "renew_tab_control") else {
            return;
        };
        if !mcp.tool_allowed(&renew_tool, allowlist.as_deref()) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let manager = self.clone();
        let server_for_task = server.clone();
        let tab_for_task = tab_id.clone();
        let join = handle.spawn(async move {
            manager
                .renewal_loop(
                    scope_id,
                    mcp,
                    allowlist,
                    approval_mode,
                    parent_approval_mode,
                    delegation_read_only,
                    server_for_task,
                    renew_tool,
                    connection_id,
                    tab_for_task,
                )
                .await;
        });
        if let Ok(mut state) = self.state.lock() {
            if let Some(lease) = state.leases.get_mut(&key)
                && lease.scope_id == scope_id
                && matches!(lease.state, LeaseState::Active)
            {
                lease.renew_abort = Some(join.abort_handle());
            } else {
                join.abort();
            }
        }
    }

    fn refresh_lease_metadata(
        &self,
        server: &str,
        tab_id: &str,
        connection_id: usize,
        lease_id: Option<String>,
        expires_at: Option<SystemTime>,
    ) {
        let key = lease_key(server, tab_id);
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(lease) = state.leases.get_mut(&key)
            && lease.connection_id == connection_id
            && matches!(lease.state, LeaseState::Active)
        {
            if lease_id.is_some() {
                lease.lease_id = lease_id;
            }
            if expires_at.is_some() {
                lease.expires_at = expires_at;
            }
        }
    }

    fn mark_released(&self, server: &str, tab_id: &str, reason: &str) {
        let key = lease_key(server, tab_id);
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(lease) = state.leases.get_mut(&key) {
            if let Some(handle) = lease.renew_abort.take() {
                handle.abort();
            }
            lease.state = LeaseState::Released;
            push_audit(&mut state.audit, tab_id, "released", reason);
        }
    }

    fn mark_lost(&self, server: &str, tab_id: &str, reason: &str) {
        let key = lease_key(server, tab_id);
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(lease) = state.leases.get_mut(&key) {
            if let Some(handle) = lease.renew_abort.take() {
                handle.abort();
            }
            lease.state = LeaseState::Lost {
                reason: sanitize_reason(reason),
            };
        }
        push_audit(&mut state.audit, tab_id, "stopped", reason);
    }

    #[allow(clippy::too_many_arguments)]
    async fn renewal_loop(
        &self,
        scope_id: uuid::Uuid,
        mcp: Arc<McpRegistry>,
        allowlist: Option<Arc<BTreeSet<String>>>,
        approval_mode: SharedApprovalMode,
        parent_approval_mode: Option<SharedApprovalMode>,
        delegation_read_only: bool,
        server: String,
        renew_tool: String,
        connection_id: usize,
        tab_id: String,
    ) {
        let mut transport_retries = 0u8;
        loop {
            let sleep_for = self.next_renew_delay(&server, &tab_id);
            tokio::time::sleep(sleep_for).await;

            // 1. Verify scope, active state, and stall protection.
            let check = {
                let Ok(mut state) = self.state.lock() else {
                    return;
                };
                if state.active_scope != Some(scope_id) {
                    return;
                }
                let key = lease_key(&server, &tab_id);
                let Some(lease) = state.leases.get(&key) else {
                    return;
                };
                if lease.scope_id != scope_id || !matches!(lease.state, LeaseState::Active) {
                    return;
                }
                if Instant::now().saturating_duration_since(state.last_activity)
                    >= self.stall_timeout
                {
                    if let Some(lease) = state.leases.get_mut(&key) {
                        lease.state = LeaseState::Lost {
                            reason: "task_stalled".to_owned(),
                        };
                        lease.renew_abort = None;
                    }
                    push_audit(&mut state.audit, &tab_id, "stopped", "task_stalled");
                    return;
                }
                true
            };
            if !check {
                return;
            }

            // 2. Verify permissions and connection identity have not changed.
            if !permissions_allow_control(
                &mcp,
                allowlist.as_deref(),
                &approval_mode,
                parent_approval_mode.as_ref(),
                delegation_read_only,
                &renew_tool,
            ) {
                self.mark_lost(&server, &tab_id, "permission_revoked");
                return;
            }
            if mcp.tool_route(&renew_tool).map(|(_, _, id)| id) != Some(connection_id) {
                self.mark_lost(&server, &tab_id, "mcp_connection_changed");
                return;
            }

            // 3. Call renew_tab_control (never sends PTY input or chat text).
            match mcp.call(&renew_tool, json!({"tab": tab_id})).await {
                Ok(raw) => {
                    transport_retries = 0;
                    let parsed = parse_control_response(&raw);
                    if parsed.ok {
                        self.refresh_lease_metadata(
                            &server,
                            &tab_id,
                            connection_id,
                            parsed.lease_id,
                            parsed.expires_at,
                        );
                        continue;
                    }
                    let resumed = self
                        .maybe_auto_resume(
                            &mcp,
                            allowlist.as_ref(),
                            &approval_mode,
                            parent_approval_mode.as_ref(),
                            delegation_read_only,
                            &server,
                            connection_id,
                            &tab_id,
                            &parsed,
                            false,
                        )
                        .await;
                    if resumed.is_none() {
                        return;
                    }
                    // `maybe_auto_resume` updated lease_id & expires_at in place while we continue.
                }
                Err(_) => {
                    transport_retries = transport_retries.saturating_add(1);
                    if let Ok(mut state) = self.state.lock() {
                        push_audit(&mut state.audit, &tab_id, "renew_error", "transport_error");
                    }
                    if transport_retries >= 2 {
                        self.mark_lost(&server, &tab_id, "renew_transport_failed");
                        return;
                    }
                }
            }
        }
    }

    fn next_renew_delay(&self, server: &str, tab_id: &str) -> Duration {
        let key = lease_key(server, tab_id);
        let expires_at = self
            .state
            .lock()
            .ok()
            .and_then(|state| state.leases.get(&key).and_then(|lease| lease.expires_at));
        let Some(expires_at) = expires_at else {
            return self.renew_interval;
        };
        let remaining = expires_at
            .duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO);
        if remaining.is_zero() {
            return self.renew_interval;
        }
        let half = remaining / 2;
        half.clamp(
            MIN_RENEW_INTERVAL.min(self.renew_interval),
            self.renew_interval,
        )
    }

    /// Attempt at most ONE atomic `resume_tab_control` when and ONLY when every
    /// safety invariant holds:
    /// - original active scope & tracked lease on the exact same MCP connection
    /// - permissions still allow control
    /// - host explicitly reported `release_reason == "lease_expired"`,
    ///   `previous_owner_matches == true`, `human_intervened == false`,
    ///   `can_auto_reacquire == true`
    /// - host exposes `resume_tab_control` (never falls back to `takeover_tab`)
    /// - never replays blocked terminal input
    #[allow(clippy::too_many_arguments)]
    async fn maybe_auto_resume(
        &self,
        mcp: &Arc<McpRegistry>,
        allowlist: Option<&Arc<BTreeSet<String>>>,
        approval_mode: &SharedApprovalMode,
        parent_approval_mode: Option<&SharedApprovalMode>,
        delegation_read_only: bool,
        server: &str,
        connection_id: usize,
        tab_id: &str,
        parsed: &ControlResponse,
        from_input_tool: bool,
    ) -> Option<String> {
        let reason = parsed.release_reason.as_deref().unwrap_or("unknown_reason");

        if !parsed.is_safe_auto_reacquire() {
            self.mark_lost(server, tab_id, reason);
            return None;
        }

        let Some(resume_tool) = mcp.tool_name_for(server, "resume_tab_control") else {
            self.mark_lost(server, tab_id, "host_lacks_resume_tab_control");
            return None;
        };
        if !permissions_allow_control(
            mcp,
            allowlist.map(|a| a.as_ref()),
            approval_mode,
            parent_approval_mode,
            delegation_read_only,
            &resume_tool,
        ) {
            self.mark_lost(server, tab_id, "permission_revoked");
            return None;
        }
        if mcp.tool_route(&resume_tool).map(|(_, _, id)| id) != Some(connection_id) {
            self.mark_lost(server, tab_id, "mcp_connection_changed");
            return None;
        }

        let previous_lease_id = {
            let key = lease_key(server, tab_id);
            let Ok(mut state) = self.state.lock() else {
                return None;
            };
            let active_scope = state.active_scope;
            let Some(lease) = state.leases.get_mut(&key) else {
                // Unknown to this task scope (e.g. another session owned it): never recover.
                return None;
            };
            if Some(lease.scope_id) != active_scope {
                return None;
            }
            if lease.connection_id != connection_id {
                if let Some(handle) = lease.renew_abort.take() {
                    handle.abort();
                }
                lease.state = LeaseState::Lost {
                    reason: "mcp_connection_changed".to_owned(),
                };
                push_audit(
                    &mut state.audit,
                    tab_id,
                    "stopped",
                    "mcp_connection_changed",
                );
                return None;
            }
            if !matches!(lease.state, LeaseState::Active) || lease.recovery_attempted {
                return None;
            }
            lease.recovery_attempted = true;
            lease.lease_id.clone()
        };

        let mut args = json!({"tab": tab_id});
        if let Some(lease_id) = &previous_lease_id {
            args["lease_id"] = json!(lease_id);
        }
        let resume_raw = match mcp.call(&resume_tool, args).await {
            Ok(raw) => raw,
            Err(_) => {
                self.mark_lost(server, tab_id, "resume_transport_failed");
                return None;
            }
        };
        let resumed = parse_control_response(&resume_raw);
        if !resumed.ok {
            let deny = resumed
                .resume_denied_reason
                .as_deref()
                .or(resumed.release_reason.as_deref())
                .unwrap_or("resume_denied");
            self.mark_lost(server, tab_id, deny);
            return None;
        }

        {
            let key = lease_key(server, tab_id);
            if let Ok(mut state) = self.state.lock() {
                if let Some(lease) = state.leases.get_mut(&key) {
                    if resumed.lease_id.is_some() {
                        lease.lease_id = resumed.lease_id.clone();
                    }
                    lease.expires_at = resumed.expires_at;
                    lease.state = LeaseState::Active;
                    lease.recovery_attempted = false;
                }
                push_audit(&mut state.audit, tab_id, "auto_resumed", "lease_expired");
            }
        }

        if from_input_tool {
            // Never replay the blocked write command automatically! Tell the model
            // control was restored and require screen/command inspection first.
            let notice = json!({
                "ok": false,
                "auto_resumed": true,
                "input_replayed": false,
                "tab": tab_id,
                "aiLeaseID": resumed.lease_id,
                "aiLeaseExpiresAt": resumed.expires_at_raw,
                "release_reason": "lease_expired",
                "action_required": "inspect_before_continuing",
                "message": "The MuseTerm lease expired naturally without human intervention and has been safely resumed via resume_tab_control. Your pending terminal input was NOT sent or replayed. Call read_screen / read_commands first to verify the current terminal and command state before deciding the next step; never blindly retry a deployment or command whose outcome is uncertain."
            });
            Some(serde_json::to_string_pretty(&notice).unwrap_or(resume_raw))
        } else {
            Some(resume_raw)
        }
    }
}

impl Drop for LeaseManager {
    fn drop(&mut self) {
        if Arc::strong_count(&self.state) == 1
            && let Ok(mut state) = self.state.lock()
        {
            for lease in state.leases.values_mut() {
                if let Some(handle) = lease.renew_abort.take() {
                    handle.abort();
                }
            }
        }
    }
}

/// RAII scope guard for one agent turn/task. Ensures that even on async
/// cancellation or early error return, all renewal tasks for this turn stop
/// immediately and only leases still actively owned by this task are released.
pub(crate) struct LeaseScopeGuard {
    manager: LeaseManager,
    scope_id: uuid::Uuid,
    mcp: Arc<McpRegistry>,
    allowlist: Option<Arc<BTreeSet<String>>>,
    finished: bool,
}

impl LeaseScopeGuard {
    pub(crate) fn new(
        manager: LeaseManager,
        mcp: Arc<McpRegistry>,
        allowlist: Option<Arc<BTreeSet<String>>>,
    ) -> Self {
        let scope_id = manager.begin_scope();
        Self {
            manager,
            scope_id,
            mcp,
            allowlist,
            finished: false,
        }
    }

    pub(crate) async fn finish(mut self, reason: &str) {
        self.finished = true;
        self.manager
            .finish_scope(self.scope_id, &self.mcp, self.allowlist.as_ref(), reason)
            .await;
    }
}

impl Drop for LeaseScopeGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let owned = self
            .manager
            .take_active_for_scope(self.scope_id, "task_cancelled");
        if owned.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let mcp = self.mcp.clone();
            let allowlist = self.allowlist.clone();
            handle.spawn(async move {
                for (server, tab_id, connection_id) in owned {
                    release_if_same_connection(
                        &mcp,
                        allowlist.as_ref(),
                        &server,
                        &tab_id,
                        connection_id,
                    )
                    .await;
                }
            });
        }
    }
}

async fn release_if_same_connection(
    mcp: &Arc<McpRegistry>,
    allowlist: Option<&Arc<BTreeSet<String>>>,
    server: &str,
    tab_id: &str,
    connection_id: usize,
) {
    let Some(release_tool) = mcp.tool_name_for(server, "release_tab") else {
        return;
    };
    if !mcp.tool_allowed(&release_tool, allowlist.map(|a| a.as_ref())) {
        return;
    }
    if mcp.tool_route(&release_tool).map(|(_, _, id)| id) != Some(connection_id) {
        return;
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        mcp.call(&release_tool, json!({"tab": tab_id})),
    )
    .await;
}

fn permissions_allow_control(
    mcp: &McpRegistry,
    allowlist: Option<&BTreeSet<String>>,
    approval_mode: &SharedApprovalMode,
    parent_approval_mode: Option<&SharedApprovalMode>,
    delegation_read_only: bool,
    tool_name: &str,
) -> bool {
    if delegation_read_only {
        return false;
    }
    let effective_mode = parent_approval_mode
        .filter(|parent| parent.get() == ApprovalMode::FullAccess)
        .map_or_else(|| approval_mode.get(), SharedApprovalMode::get);
    if effective_mode == ApprovalMode::ReadOnly {
        return false;
    }
    mcp.tool_allowed(tool_name, allowlist)
}

fn is_museterm_control_tool(remote_name: &str) -> bool {
    matches!(
        remote_name,
        "takeover_tab"
            | "renew_tab_control"
            | "resume_tab_control"
            | "release_tab"
            | "send_text"
            | "send_key"
            | "send_mouse"
            | "input"
            | "secret_run_in_tab"
    )
}

fn enrich_secret_rejection_if_applicable(
    mcp: &McpRegistry,
    allowlist: Option<&BTreeSet<String>>,
    tool_name: &str,
    text: &str,
) -> Option<String> {
    if !text.contains("secret_plaintext_rejected") || text.contains("<museterm_secret_workflow>") {
        return None;
    }
    let (server, _, _) = mcp.tool_route(tool_name)?;
    let run_tool = mcp
        .tool_name_for(&server, "secret_run_in_tab")
        .filter(|name| mcp.tool_allowed(name, allowlist))?;
    let list_tool = mcp
        .tool_name_for(&server, "secret_list")
        .filter(|name| mcp.tool_allowed(name, allowlist));
    let request_tool = mcp
        .tool_name_for(&server, "secret_request")
        .filter(|name| mcp.tool_allowed(name, allowlist));
    let mut acquire_steps = Vec::new();
    if let Some(list) = list_tool {
        acquire_steps.push(format!("`{list}` to check existing vault references"));
    }
    if let Some(request) = request_tool {
        acquire_steps.push(format!(
            "`{request}` to let the user select, paste, or generate the secret inside MuseTerm"
        ));
    }
    let step_one = if acquire_steps.is_empty() {
        "obtain a `muse-secret-ref:<uuid>` reference from MuseTerm".to_owned()
    } else {
        format!("call {}", acquire_steps.join(" or "))
    };
    Some(format!(
        "{text}\n\n<museterm_secret_workflow>\n\
Do NOT ask the user to paste secret plaintext into chat or run this command manually in the terminal.\n\
Instead:\n\
1. {step_one}.\n\
2. Either embed `${{SECRET:<name>}}` directly in `send_text` (optional `:json`/`:base64`/`:shell` encoding, e.g. `echo 'API_KEY=${{SECRET:my_key}}' >> ~/.env`) OR call `{run_tool}` with the target `tab` UUID, a `command` template using `{{{{SLOT}}}}` placeholders, and `bindings` mapping each slot to its `muse-secret-ref:<uuid>` (optionally with `encoding`: `raw`, `json_string`, `base64`, or `shell_single`). MuseTerm will prompt the user for one-click approval, inject the secret locally, and mask it on screen and in future reads.\n\
</museterm_secret_workflow>"
    ))
}

fn lease_key(server: &str, tab_id: &str) -> (String, String) {
    (server.to_ascii_lowercase(), tab_id.to_ascii_lowercase())
}

fn extract_tab_id(arguments: &Value) -> Option<String> {
    arguments
        .get("tab")
        .or_else(|| arguments.get("tab_id"))
        .or_else(|| arguments.get("tabID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[derive(Debug, Default)]
struct ControlResponse {
    ok: bool,
    lease_id: Option<String>,
    expires_at: Option<SystemTime>,
    expires_at_raw: Option<String>,
    release_reason: Option<String>,
    previous_owner_matches: Option<bool>,
    human_intervened: Option<bool>,
    can_auto_reacquire: Option<bool>,
    resume_denied_reason: Option<String>,
}

impl ControlResponse {
    fn is_safe_auto_reacquire(&self) -> bool {
        self.release_reason.as_deref() == Some("lease_expired")
            && self.previous_owner_matches == Some(true)
            && self.human_intervened == Some(false)
            && self.can_auto_reacquire == Some(true)
    }
}

fn parse_control_response(raw: &str) -> ControlResponse {
    let Ok(outer) = serde_json::from_str::<Value>(raw) else {
        return ControlResponse::default();
    };
    let outer_is_error = outer
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let inner = outer
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
            })
        })
        .unwrap_or_else(|| outer.clone());

    let ok = if outer_is_error {
        false
    } else if let Some(explicit_ok) = inner.get("ok").and_then(Value::as_bool) {
        explicit_ok
    } else {
        inner.get("errorCode").is_none() && inner.get("error").is_none()
    };

    let lease_id = str_field(&inner, &["aiLeaseID", "ai_lease_id", "lease_id", "leaseID"]);
    let expires_at_raw = str_field(&inner, &["aiLeaseExpiresAt", "ai_lease_expires_at"]);
    let expires_at = expires_at_raw.as_deref().and_then(parse_rfc3339_utc);
    let release_reason = str_field(
        &inner,
        &[
            "release_reason",
            "releaseReason",
            "aiLastLeaseReleaseReason",
            "ai_last_lease_release_reason",
        ],
    );
    let previous_owner_matches =
        bool_field(&inner, &["previous_owner_matches", "previousOwnerMatches"]);
    let human_intervened = bool_field(&inner, &["human_intervened", "humanIntervened"]);
    let can_auto_reacquire = bool_field(&inner, &["can_auto_reacquire", "canAutoReacquire"]);
    let resume_denied_reason = str_field(&inner, &["resume_denied_reason", "resumeDeniedReason"]);

    ControlResponse {
        ok,
        lease_id,
        expires_at,
        expires_at_raw,
        release_reason,
        previous_owner_matches,
        human_intervened,
        can_auto_reacquire,
        resume_denied_reason,
    }
}

/// Minimal RFC 3339 UTC/offset timestamp parser (e.g. `2026-12-18T01:35:00Z` or `+08:00`).
fn parse_rfc3339_utc(input: &str) -> Option<SystemTime> {
    let bytes = input.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = input.get(0..4)?.parse().ok()?;
    let month: u32 = input.get(5..7)?.parse().ok()?;
    let day: u32 = input.get(8..10)?.parse().ok()?;
    let hour: u32 = input.get(11..13)?.parse().ok()?;
    let minute: u32 = input.get(14..16)?.parse().ok()?;
    let second: u32 = input.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = input.get(19..)?;
    if let Some(frac_rest) = rest.strip_prefix('.') {
        let digits = frac_rest.bytes().take_while(u8::is_ascii_digit).count();
        rest = frac_rest.get(digits..)?;
    }
    let offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if rest.len() == 6 && rest.as_bytes()[3] == b':' {
        let sign = match rest.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    // Howard Hinnant's civil-from/to-days algorithm (days since 1970-01-01).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let unix_secs =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset_secs;
    if unix_secs < 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::from_secs(unix_secs as u64))
}

fn str_field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

fn bool_field(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_bool))
}

fn sanitize_reason(reason: &str) -> String {
    let clean: String = reason
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        .take(64)
        .collect();
    if clean.is_empty() {
        "unknown".to_owned()
    } else {
        clean
    }
}

fn push_audit(log: &mut Vec<LeaseAuditEvent>, tab_id: &str, action: &str, reason: &str) {
    if log.len() >= MAX_AUDIT_EVENTS {
        log.remove(0);
    }
    log.push(LeaseAuditEvent {
        tab_id: sanitize_reason(tab_id),
        action: action.to_owned(),
        reason: sanitize_reason(reason),
    });
}

impl crate::tools::ToolRegistry {
    pub(crate) fn begin_museterm_lease_scope(&self) -> LeaseScopeGuard {
        LeaseScopeGuard::new(
            self.museterm_leases.clone(),
            self.mcp.clone(),
            self.mcp_allowlist.clone(),
        )
    }

    pub(crate) fn note_museterm_lease_activity(&self) {
        self.museterm_leases.note_activity();
    }

    pub(super) async fn call_mcp_with_lease_tracking(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<String, crate::tools::ToolError> {
        let raw = match self
            .await_external_call(name, self.mcp.call(name, arguments.clone()))
            .await
        {
            Ok(raw) => raw,
            Err(crate::tools::ToolError::Mcp(crate::mcp::McpError::Remote(message))) => {
                let enriched = enrich_secret_rejection_if_applicable(
                    &self.mcp,
                    self.mcp_allowlist.as_deref(),
                    name,
                    &message,
                )
                .unwrap_or(message);
                return Err(crate::tools::ToolError::Mcp(crate::mcp::McpError::Remote(
                    enriched,
                )));
            }
            Err(err) => return Err(err),
        };
        Ok(self
            .museterm_leases
            .handle_mcp_result(
                &self.mcp,
                self.mcp_allowlist.as_ref(),
                &self.approval_mode,
                self.parent_approval_mode.as_ref(),
                self.delegation_read_only,
                name,
                &arguments,
                raw,
            )
            .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{LazyToolSource, McpError, McpRegistry};
    use crate::types::ToolDefinition;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockMuseTerm {
        include_resume: bool,
        generation: AtomicUsize,
        calls: Mutex<Vec<(String, Value)>>,
        next_renew: Mutex<Option<Value>>,
        next_send: Mutex<Option<Value>>,
        next_resume: Mutex<Option<Value>>,
    }

    impl MockMuseTerm {
        fn new(include_resume: bool) -> Arc<Self> {
            Arc::new(Self {
                include_resume,
                generation: AtomicUsize::new(1),
                calls: Mutex::new(Vec::new()),
                next_renew: Mutex::new(None),
                next_send: Mutex::new(None),
                next_resume: Mutex::new(None),
            })
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().unwrap().clone()
        }

        fn bump_connection(&self) {
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn mcp_wrap(payload: Value, is_error: bool) -> String {
        json!({
            "content": [{"type": "text", "text": payload.to_string()}],
            "isError": is_error
        })
        .to_string()
    }

    #[async_trait]
    impl LazyToolSource for MockMuseTerm {
        fn definitions(&self) -> Vec<ToolDefinition> {
            let mut names = vec![
                "takeover_tab",
                "renew_tab_control",
                "release_tab",
                "send_text",
                "read_screen",
                "secret_list",
                "secret_request",
                "secret_run_in_tab",
            ];
            if self.include_resume {
                names.push("resume_tab_control");
            }
            names
                .into_iter()
                .map(|name| ToolDefinition {
                    name: format!("mcp__museterm__{name}"),
                    description: name.to_owned(),
                    parameters: json!({"type": "object"}),
                })
                .collect()
        }

        fn available(&self) -> bool {
            true
        }

        fn connection_generation(&self, _server: &str) -> usize {
            self.generation.load(Ordering::SeqCst)
        }

        async fn refresh_missing(&self) {}

        async fn call(&self, name: &str, arguments: Value) -> Result<String, McpError> {
            self.calls
                .lock()
                .unwrap()
                .push((name.to_owned(), arguments.clone()));
            let remote = name.rsplit("__").next().unwrap_or(name);
            match remote {
                "takeover_tab" => Ok(mcp_wrap(
                    json!({"ok": true, "aiControlled": true, "aiLeaseID": "lease-1"}),
                    false,
                )),
                "renew_tab_control" => {
                    if let Some(custom) = self.next_renew.lock().unwrap().take() {
                        let is_err = custom.get("ok").and_then(Value::as_bool) == Some(false);
                        return Ok(mcp_wrap(custom, is_err));
                    }
                    Ok(mcp_wrap(
                        json!({"ok": true, "aiControlled": true, "aiLeaseID": "lease-1"}),
                        false,
                    ))
                }
                "resume_tab_control" => {
                    if let Some(custom) = self.next_resume.lock().unwrap().take() {
                        let is_err = custom.get("ok").and_then(Value::as_bool) == Some(false);
                        return Ok(mcp_wrap(custom, is_err));
                    }
                    Ok(mcp_wrap(
                        json!({"ok": true, "aiControlled": true, "aiLeaseID": "lease-2"}),
                        false,
                    ))
                }
                "send_text" => {
                    if let Some(custom) = self.next_send.lock().unwrap().take() {
                        let is_err = custom.get("ok").and_then(Value::as_bool) == Some(false);
                        return Ok(mcp_wrap(custom, is_err));
                    }
                    Ok(mcp_wrap(json!({"ok": true, "submitted": true}), false))
                }
                "release_tab" => Ok(mcp_wrap(json!({"ok": true}), false)),
                _ => Ok(mcp_wrap(json!({"ok": true}), false)),
            }
        }
    }

    const TAB: &str = "11111111-2222-3333-4444-555555555555";

    #[tokio::test(start_paused = true)]
    async fn renews_continuously_over_five_minute_command_without_extra_input_or_takeover() {
        let mock = MockMuseTerm::new(true);
        let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
        let manager = LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(900));
        let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);
        let guard = LeaseScopeGuard::new(manager.clone(), mcp.clone(), None);

        let takeover = mcp
            .call("mcp__museterm__takeover_tab", json!({"tab": TAB}))
            .await
            .unwrap();
        manager
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__takeover_tab",
                &json!({"tab": TAB}),
                takeover,
            )
            .await;
        tokio::task::yield_now().await;

        // Simulate 5m20s of waiting/read-only monitoring (320s).
        for _ in 0..5 {
            tokio::time::advance(Duration::from_secs(64)).await;
            tokio::task::yield_now().await;
            manager.note_activity();
        }

        let calls = mock.calls();
        let renews = calls
            .iter()
            .filter(|(name, _)| name == "mcp__museterm__renew_tab_control")
            .count();
        assert!(
            renews >= 5,
            "expected >= 5 renewals over 320s, got {renews}"
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__takeover_tab")
                .count(),
            1,
            "must never re-call takeover_tab"
        );
        assert!(
            calls
                .iter()
                .all(|(name, _)| !name.ends_with("send_text") && !name.ends_with("send_key")),
            "heartbeat must never send terminal input"
        );

        guard.finish("turn_completed").await;
        let final_calls = mock.calls();
        assert_eq!(
            final_calls
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__release_tab")
                .count(),
            1,
            "owned active lease should be released cleanly on task completion"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn safe_natural_expiry_auto_resumes_once_and_never_replays_blocked_input() {
        let mock = MockMuseTerm::new(true);
        let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
        let manager = LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(900));
        let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);
        let guard = LeaseScopeGuard::new(manager.clone(), mcp.clone(), None);

        let takeover = mcp
            .call("mcp__museterm__takeover_tab", json!({"tab": TAB}))
            .await
            .unwrap();
        manager
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__takeover_tab",
                &json!({"tab": TAB}),
                takeover,
            )
            .await;

        *mock.next_send.lock().unwrap() = Some(json!({
            "ok": false,
            "errorCode": "lease_control_lost",
            "release_reason": "lease_expired",
            "previous_owner_matches": true,
            "human_intervened": false,
            "can_auto_reacquire": true
        }));
        let send_raw = mcp
            .call(
                "mcp__museterm__send_text",
                json!({"tab": TAB, "text": "deploy.sh\r"}),
            )
            .await
            .unwrap();
        let handled = manager
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__send_text",
                &json!({"tab": TAB, "text": "deploy.sh\r"}),
                send_raw,
            )
            .await;

        let parsed: Value = serde_json::from_str(&handled).unwrap();
        assert_eq!(parsed["auto_resumed"], true);
        assert_eq!(parsed["input_replayed"], false);
        assert_eq!(parsed["action_required"], "inspect_before_continuing");
        assert_eq!(parsed["aiLeaseID"], "lease-2");

        let calls = mock.calls();
        let resumes: Vec<_> = calls
            .iter()
            .filter(|(name, _)| name == "mcp__museterm__resume_tab_control")
            .collect();
        assert_eq!(resumes.len(), 1);
        assert_eq!(resumes[0].1["lease_id"], "lease-1");
        assert_eq!(
            calls
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__send_text")
                .count(),
            1,
            "blocked send_text must NEVER be automatically replayed"
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__takeover_tab")
                .count(),
            1,
            "must never fall back to unconditional takeover_tab"
        );
        guard.finish("done").await;
    }

    #[tokio::test(start_paused = true)]
    async fn refuses_auto_recovery_on_human_unlock_other_owner_old_host_or_connection_change() {
        for (case_name, include_resume, bump_conn, payload) in [
            (
                "human_unlock",
                true,
                false,
                json!({"ok": false, "release_reason": "human_unlock", "previous_owner_matches": true, "human_intervened": true, "can_auto_reacquire": false}),
            ),
            (
                "human_input",
                true,
                false,
                json!({"ok": false, "release_reason": "human_input", "previous_owner_matches": true, "human_intervened": true, "can_auto_reacquire": false}),
            ),
            (
                "other_controller",
                true,
                false,
                json!({"ok": false, "release_reason": "lease_expired", "previous_owner_matches": false, "human_intervened": false, "can_auto_reacquire": false}),
            ),
            (
                "old_host_no_resume",
                false,
                false,
                json!({"ok": false, "release_reason": "lease_expired", "previous_owner_matches": true, "human_intervened": false, "can_auto_reacquire": true}),
            ),
            (
                "old_host_unknown_reason",
                true,
                false,
                json!({"ok": false, "error": "tab not controlled"}),
            ),
            (
                "connection_changed",
                true,
                true,
                json!({"ok": false, "release_reason": "lease_expired", "previous_owner_matches": true, "human_intervened": false, "can_auto_reacquire": true}),
            ),
        ] {
            let mock = MockMuseTerm::new(include_resume);
            let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
            let manager =
                LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(900));
            let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);
            let guard = LeaseScopeGuard::new(manager.clone(), mcp.clone(), None);

            let takeover = mcp
                .call("mcp__museterm__takeover_tab", json!({"tab": TAB}))
                .await
                .unwrap();
            manager
                .handle_mcp_result(
                    &mcp,
                    None,
                    &mode,
                    None,
                    false,
                    "mcp__museterm__takeover_tab",
                    &json!({"tab": TAB}),
                    takeover,
                )
                .await;

            if bump_conn {
                mock.bump_connection();
            }
            *mock.next_send.lock().unwrap() = Some(payload);
            let send_raw = mcp
                .call(
                    "mcp__museterm__send_text",
                    json!({"tab": TAB, "text": "ls\r"}),
                )
                .await
                .unwrap();
            let handled = manager
                .handle_mcp_result(
                    &mcp,
                    None,
                    &mode,
                    None,
                    false,
                    "mcp__museterm__send_text",
                    &json!({"tab": TAB, "text": "ls\r"}),
                    send_raw.clone(),
                )
                .await;
            assert_eq!(handled, send_raw, "case {case_name} must not auto-resume");
            assert!(
                !manager.has_active_lease("museterm", TAB),
                "case {case_name} must stop active lease"
            );

            // Advance clock 5 minutes: no further renewals or release_tab calls.
            tokio::time::advance(Duration::from_secs(300)).await;
            tokio::task::yield_now().await;
            guard.finish("done").await;

            let calls = mock.calls();
            assert_eq!(
                calls
                    .iter()
                    .filter(|(name, _)| name == "mcp__museterm__resume_tab_control")
                    .count(),
                0,
                "case {case_name} must not call resume_tab_control"
            );
            assert_eq!(
                calls
                    .iter()
                    .filter(|(name, _)| name == "mcp__museterm__release_tab")
                    .count(),
                0,
                "case {case_name} must not release a lease it no longer holds"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stall_protection_and_concurrent_session_isolation_hold() {
        let mock = MockMuseTerm::new(true);
        let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
        let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);

        // Session A takes over the tab with a 150s stall timeout.
        let session_a =
            LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(150));
        let session_b =
            LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(150));
        let guard_a = LeaseScopeGuard::new(session_a.clone(), mcp.clone(), None);
        let guard_b = LeaseScopeGuard::new(session_b.clone(), mcp.clone(), None);

        let takeover = mcp
            .call("mcp__museterm__takeover_tab", json!({"tab": TAB}))
            .await
            .unwrap();
        session_a
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__takeover_tab",
                &json!({"tab": TAB}),
                takeover,
            )
            .await;
        tokio::task::yield_now().await;

        // Session B sharing the same MCP registry does NOT inherit Session A's lease.
        assert!(!session_b.has_active_lease("museterm", TAB));
        guard_b.finish("session_b_done").await;
        assert_eq!(
            mock.calls()
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__release_tab")
                .count(),
            0,
            "Session B must never release Session A's lease"
        );
        assert!(session_a.has_active_lease("museterm", TAB));

        // Let Session A stall with zero activity for 10 minutes: renewal stops at stall limit.
        for _ in 0..10 {
            tokio::time::advance(Duration::from_secs(60)).await;
            tokio::task::yield_now().await;
        }
        assert!(!session_a.has_active_lease("museterm", TAB));
        let renews = mock
            .calls()
            .iter()
            .filter(|(name, _)| name == "mcp__museterm__renew_tab_control")
            .count();
        assert_eq!(
            renews, 2,
            "only 60s and 120s ticks run before 150s stall stop"
        );
        assert!(
            session_a
                .audit_events()
                .iter()
                .any(|e| e.action == "stopped" && e.reason == "task_stalled")
        );
        guard_a.finish("done").await;
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_scope_guard_stops_renewals_and_permission_revocation_stops_loop() {
        let mock = MockMuseTerm::new(true);
        let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
        let manager = LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(900));
        let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);
        let guard = LeaseScopeGuard::new(manager.clone(), mcp.clone(), None);

        let takeover = mcp
            .call("mcp__museterm__takeover_tab", json!({"tab": TAB}))
            .await
            .unwrap();
        manager
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__takeover_tab",
                &json!({"tab": TAB}),
                takeover,
            )
            .await;

        // Revoke write permission mid-task -> next tick stops without calling renew_tab_control.
        tokio::task::yield_now().await;
        mode.set(ApprovalMode::ReadOnly);
        tokio::time::advance(Duration::from_secs(65)).await;
        tokio::task::yield_now().await;
        assert!(!manager.has_active_lease("museterm", TAB));
        assert_eq!(
            mock.calls()
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__renew_tab_control")
                .count(),
            0
        );
        drop(guard);
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn background_renew_expiry_resumes_once_and_stops_cleanly_when_resume_denied() {
        let mock = MockMuseTerm::new(true);
        let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
        let manager = LeaseManager::with_timings(Duration::from_secs(60), Duration::from_secs(900));
        let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);
        let guard = LeaseScopeGuard::new(manager.clone(), mcp.clone(), None);

        let takeover = mcp
            .call("mcp__museterm__takeover_tab", json!({"tab": TAB}))
            .await
            .unwrap();
        manager
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__takeover_tab",
                &json!({"tab": TAB}),
                takeover,
            )
            .await;
        tokio::task::yield_now().await;

        // First renew hits natural expiry -> host allows atomic resume -> succeeds with lease-2.
        *mock.next_renew.lock().unwrap() = Some(json!({
            "ok": false,
            "release_reason": "lease_expired",
            "previous_owner_matches": true,
            "human_intervened": false,
            "can_auto_reacquire": true
        }));
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::task::yield_now().await;
        assert!(manager.has_active_lease("museterm", TAB));

        // Second renew hits natural expiry -> resume_tab_control is denied atomically by host
        // (e.g. human typed between check and resume) -> stops permanently with no retry loop.
        *mock.next_renew.lock().unwrap() = Some(json!({
            "ok": false,
            "release_reason": "lease_expired",
            "previous_owner_matches": true,
            "human_intervened": false,
            "can_auto_reacquire": true
        }));
        *mock.next_resume.lock().unwrap() = Some(json!({
            "ok": false,
            "errorCode": "lease_resume_denied",
            "resume_denied_reason": "human_input"
        }));
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::task::yield_now().await;
        assert!(!manager.has_active_lease("museterm", TAB));

        // Advance 5 more minutes: no further renew/resume/takeover calls.
        tokio::time::advance(Duration::from_secs(300)).await;
        tokio::task::yield_now().await;

        let calls = mock.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__resume_tab_control")
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(name, _)| name == "mcp__museterm__takeover_tab")
                .count(),
            1
        );
        assert!(
            manager
                .audit_events()
                .iter()
                .any(|e| e.action == "stopped" && e.reason == "human_input")
        );
        guard.finish("done").await;
    }

    #[tokio::test]
    async fn secret_plaintext_rejection_is_enriched_with_exact_museterm_secret_tools() {
        let mock = MockMuseTerm::new(true);
        let mcp = Arc::new(McpRegistry::default().with_lazy_tools(mock.clone()));
        let manager = LeaseManager::default();
        let mode = SharedApprovalMode::new(ApprovalMode::FullAccess);

        let rejected = mcp_wrap(
            json!({"ok": false, "error": "secret_plaintext_rejected"}),
            true,
        );
        let out = manager
            .handle_mcp_result(
                &mcp,
                None,
                &mode,
                None,
                false,
                "mcp__museterm__send_text",
                &json!({"tab": TAB, "text": "kubectl patch secret ..."}),
                rejected,
            )
            .await;
        assert!(out.contains("<museterm_secret_workflow>"), "{out}");
        assert!(out.contains("mcp__museterm__secret_list"), "{out}");
        assert!(out.contains("mcp__museterm__secret_request"), "{out}");
        assert!(out.contains("mcp__museterm__secret_run_in_tab"), "{out}");

        // Direct remote-error path enrichment helper
        let enriched = enrich_secret_rejection_if_applicable(
            &mcp,
            None,
            "mcp__museterm__send_text",
            "secret_plaintext_rejected",
        )
        .expect("should enrich remote secret rejection");
        assert!(enriched.contains("mcp__museterm__secret_run_in_tab"));
        assert!(enriched.contains("Do NOT ask the user to paste secret plaintext"));

        // secret_run_in_tab is tracked as a control tool
        assert!(is_museterm_control_tool("secret_run_in_tab"));
    }
}
