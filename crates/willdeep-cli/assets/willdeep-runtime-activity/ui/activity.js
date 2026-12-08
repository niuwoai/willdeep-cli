"use strict";

(() => {
  const REFRESH_MS = 12_000;
  const api = window.willdeep?.runtimeActivity;
  const byId = (id) => document.getElementById(id);
  const refreshButton = byId("refresh");
  const feedback = byId("feedback");
  const attentionItems = byId("attention-items");
  const trace = byId("trace");
  const workflowsSection = byId("workflows");
  const workflowsHeading = byId("workflows-heading");
  const workflowsFeedback = byId("workflows-feedback");
  const workflowsList = byId("workflows-list");
  const loadWorkflowsButton = byId("load-workflows");
  const approvalConfirm = byId("approval-confirm");
  const approvalConfirmHeading = byId("approval-confirm-heading");
  const approvalConfirmBody = byId("approval-confirm-body");
  const approvalConfirmSummary = byId("approval-confirm-summary");
  const approvalConfirmAllow = byId("approval-confirm-allow");
  const approvalConfirmDeny = byId("approval-confirm-deny");
  const approvalConfirmCancel = byId("approval-confirm-cancel");
  const canReadRuns = typeof api?.agentRuns === "function";
  const canReadWorkflows = typeof api?.workflows === "function";
  const canResolveApprovals = typeof api?.resolveApproval === "function";
  let locale;
  let copy;
  let numbers;
  let dates;
  let snapshot;
  let feedbackKey = "loading";
  let flash = null;
  let refreshing = false;
  let attentionKey;
  /** @type {{ gate: { id: string; title: string; summary: string }; decision: "allow_once" | "deny" } | null} */
  let pendingApproval = null;
  let approvalBusy = false;
  const agentRuns = new Map();
  const expandedAgents = new Set();
  let workflows;

  function element(tag, text, className) {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function message(key, values) {
    return copy[key].replace(/\{(\w+)\}/g, (_, name) => values[name]);
  }

  function label(key, fallback = "unknown") {
    return Object.hasOwn(copy, key) ? copy[key] : copy[fallback];
  }

  function reasonLabel(reason) {
    return label(reason === "retry" ? "reason_retry" : reason);
  }

  function sourceLabel(source) {
    return label(source === "task" ? "source_task" : source === "workflow" ? "source_workflow" : source);
  }

  function time(value) {
    const date = new Date(value);
    return value == null || Number.isNaN(date.getTime()) ? null : dates.format(date);
  }

  function metric(key, value) {
    return value == null ? null : message(key, { count: numbers.format(value) });
  }

  function tokens(usage) {
    return usage?.total_tokens == null ? null : metric("tokens", usage.total_tokens);
  }

  function calls(usage) {
    return usage?.model_calls == null ? null : message("calls", { count: numbers.format(usage.model_calls) });
  }

  function retry(wait) {
    return wait
      ? message("retryWait", {
        attempt: numbers.format(wait.attempt),
        delay: numbers.format(Math.round(wait.delay_ms / 1000)),
      })
      : null;
  }

  function countHeading(node, text, total) {
    node.replaceChildren(document.createTextNode(text), element("span", numbers.format(total), "count"));
  }

  function metadata(values) {
    const detail = element("div", null, "metadata");
    for (const value of values.filter(Boolean)) detail.append(element("span", value));
    return detail;
  }

  function section(key, total, open) {
    const group = element("details");
    group.dataset.group = key;
    group.open = open;
    const header = element("summary");
    countHeading(header, copy[key], total);
    group.append(header);
    return group;
  }

  function boundedNote(group, rows) {
    if (rows.total > rows.items.length) {
      group.append(element("p", message("shown", {
        shown: numbers.format(rows.items.length), total: numbers.format(rows.total),
      })));
    }
  }

  function statusReason(reason) {
    const suffix = [];
    if (reason.failure_domain) suffix.push(label(reason.failure_domain));
    if (reason.exit_code != null) suffix.push(`#${numbers.format(reason.exit_code)}`);
    return suffix.length ? `${label(reason.status)} · ${suffix.join(" · ")}` : label(reason.status);
  }

  function renderAttention(attention) {
    const key = JSON.stringify([locale, attention]);
    if (key === attentionKey) return;
    attentionKey = key;
    const focusedId = document.activeElement?.dataset.session;
    countHeading(byId("attention-heading"), copy.attention, attention.total);
    const items = element("ul", null, "attention-list");
    for (const item of attention.items) {
      const row = element("li");
      const details = element("div");
      const title = item.title || message("untitled", { id: item.session_id.slice(0, 8) });
      details.append(element("strong", title));
      if (item.current) details.append(element("span", copy.current, "current"));
      const project = element("div", null, "metadata");
      project.append(element("span", `${copy.project}: ${item.project || item.workspace}`));
      details.append(project);
      const statuses = element("div", null, "statuses");
      const reasons = Array.isArray(item.reasons) && item.reasons.length
        ? item.reasons
        : (item.statuses || []).map((status) => ({ status }));
      for (const reason of reasons) statuses.append(element("span", statusReason(reason), "status"));
      details.append(statuses);
      const actions = element("div", null, "attention-actions");
      const button = element("button", copy.open);
      button.type = "button";
      button.dataset.session = item.session_id;
      button.setAttribute("aria-label", `${copy.open} — ${title}`);
      button.addEventListener("click", async () => {
        button.disabled = true;
        try {
          await api.openAttention(item.session_id);
        } catch {
          showFeedback("navigationFailed");
        } finally {
          button.disabled = false;
        }
      });
      actions.append(button);
      const approvals = Array.isArray(item.approvals) ? item.approvals : [];
      if (canResolveApprovals) {
        for (const gate of approvals) {
          const allow = element("button", copy.approve);
          allow.type = "button";
          allow.dataset.gate = gate.id;
          allow.dataset.decision = "allow_once";
          allow.setAttribute("aria-label", `${copy.approve} — ${gate.title || title}`);
          allow.addEventListener("click", () => requestApproval(gate, "allow_once"));
          const deny = element("button", copy.deny);
          deny.type = "button";
          deny.dataset.gate = gate.id;
          deny.dataset.decision = "deny";
          deny.setAttribute("aria-label", `${copy.deny} — ${gate.title || title}`);
          deny.addEventListener("click", () => requestApproval(gate, "deny"));
          actions.append(allow, deny);
        }
      }
      row.append(details, actions);
      items.append(row);
    }
    attentionItems.replaceChildren(attention.items.length ? items : element("p", copy.clear));
    if (attention.total > attention.items.length) {
      attentionItems.append(element("p", message("shown", {
        shown: numbers.format(attention.items.length), total: numbers.format(attention.total),
      })));
    }
    if (focusedId) {
      const buttons = Array.from(items.querySelectorAll("button"));
      (buttons.find((button) => button.dataset.session === focusedId) ?? byId("attention-heading")).focus();
    }
  }

  /**
   * A confirmation region is required: the same click that would let a tool run
   * must first be acknowledged on this page. window.confirm is not available in
   * the sandboxed iframe, and a silent resolve would be worse than no control.
   */
  function requestApproval(gate, decision) {
    approvalConfirmBody.textContent = decision === "deny" ? copy.denyBody : copy.confirmBody;
    approvalConfirmSummary.textContent = gate.summary || "";
    approvalConfirmHeading.textContent = decision === "deny" ? copy.denyHeading : copy.confirmHeading;
    approvalConfirm.hidden = false;
    pendingApproval = { gate, decision };
    approvalBusy = false;
    renderApprovalConfirm();
    (decision === "deny" ? approvalConfirmDeny : approvalConfirmAllow).focus();
  }

  function cancelApproval() {
    pendingApproval = null;
    approvalBusy = false;
    approvalConfirm.hidden = true;
    renderApprovalConfirm();
    approvalConfirmBody.textContent = "";
    approvalConfirmSummary.textContent = "";
  }

  function renderApprovalConfirm() {
    approvalConfirmAllow.textContent = copy.approve;
    approvalConfirmDeny.textContent = copy.deny;
    approvalConfirmCancel.textContent = copy.cancel;
    // The confirmation region only offers the action that was chosen on the
    // row, so a stray click cannot turn an approval into a denial.
    approvalConfirmAllow.hidden = pendingApproval?.decision !== "allow_once";
    approvalConfirmDeny.hidden = pendingApproval?.decision !== "deny";
    approvalConfirmAllow.disabled = approvalBusy;
    approvalConfirmDeny.disabled = approvalBusy;
    approvalConfirmCancel.disabled = approvalBusy;
    approvalConfirmAllow.setAttribute("aria-disabled", String(approvalBusy));
    approvalConfirmDeny.setAttribute("aria-disabled", String(approvalBusy));
    approvalConfirmCancel.setAttribute("aria-disabled", String(approvalBusy));
  }

  async function submitApproval() {
    if (!pendingApproval || approvalBusy) return;
    const { gate, decision } = pendingApproval;
    approvalBusy = true;
    renderApprovalConfirm();
    approvalConfirmBody.textContent = copy.approvalPending;
    try {
      await api.resolveApproval(gate.id, decision);
      cancelApproval();
      await refresh();
      flash = "resolved";
    } catch (error) {
      cancelApproval();
      await refresh();
      flash = error.message === "runtimeActivityGateGone" ? "approvalStale"
        : error.message === "runtimeActivityDenied" || error.message === "runtimeActivityScopeDenied"
          ? "denied" : "approvalFailed";
    }
    render();
  }

  function renderTeams(session) {
    const teams = session.teams;
    if ((!teams || teams.total === 0) && !session.team_statistics_unavailable) return null;
    const group = section("teams", teams?.total ?? 0, true);
    if (session.team_statistics_unavailable) {
      group.append(element("p", copy.teamUnavailable));
    }
    if (!teams || teams.total === 0) return group;
    const list = element("ul", null, "trace-list");
    for (const team of teams.items) {
      const row = element("li", null, "team");
      const head = element("div", null, "trace-title");
      head.append(
        element("strong", message("team", { id: team.parent_session_id.slice(0, 8) })),
        element("span", `${copy.running}: ${numbers.format(team.running)} · ${copy.queued}: ${numbers.format(team.queued)} · ${copy.completed}: ${numbers.format(team.completed_runs)}`, "status"),
      );
      row.append(head);
      if (team.family_session_id) {
        row.append(metadata([message("family", { id: team.family_session_id.slice(0, 8) })]));
      }
      const policy = team.policy
        ? message("teamPolicy", {
          concurrent: numbers.format(team.policy.max_concurrent),
          queued: numbers.format(team.policy.max_queued),
          budget: team.policy.token_budget == null ? copy.unknown : numbers.format(team.policy.token_budget),
        })
        : copy.noPolicy;
      row.append(metadata([
        policy,
        tokens(team.usage),
        team.ledger_incomplete ? copy.ledgerIncomplete : null,
      ]));
      if (team.workers && team.workers.total > 0) {
        const workers = element("ul", null, "worker-list");
        for (const worker of team.workers.items) {
          const run = worker.latest_run;
          const item = element("li");
          const workerHead = element("div", null, "trace-title");
          workerHead.append(
            element("strong", run?.label || message("agent", { id: worker.agent_id.slice(0, 8) })),
            element("span", label(run?.status), "status"),
          );
          item.append(workerHead, metadata([
            run?.model,
            run?.reason ? reasonLabel(run.reason) : null,
            metric("runs", worker.run_count),
            worker.queue_position == null ? null : message("queuePosition", { count: numbers.format(worker.queue_position) }),
            tokens(run?.usage),
            tokens(worker.cumulative_usage),
          ]));
          workers.append(item);
        }
        row.append(workers);
        boundedNote(row, team.workers);
      }
      list.append(row);
    }
    group.append(list);
    boundedNote(group, teams);
    return group;
  }

  function runRows(runs) {
    if (!runs || runs.length === 0) return [element("p", copy.runHistoryEmpty)];
    const list = element("ul", null, "run-list");
    for (const run of runs) {
      const row = element("li");
      const head = element("div", null, "trace-title");
      head.append(
        element("strong", run.label || message("run", { sequence: numbers.format(run.sequence) })),
        element("span", label(run.status), "status"),
      );
      row.append(head, metadata([
        reasonLabel(run.reason),
        run.model,
        time(run.started_at_ms),
        metric("durationMs", run.finished_at_ms == null ? null : run.finished_at_ms - (run.started_at_ms ?? run.queued_at_ms)),
        tokens(run.usage),
        calls(run.usage),
        run.current_tool,
        run.delivered ? copy.delivered : copy.notDelivered,
      ]));
      list.append(row);
    }
    return [list];
  }

  function renderAgentRuns(agentId, container) {
    const state = agentRuns.get(agentId);
    if (!expandedAgents.has(agentId)) {
      container.replaceChildren();
      container.hidden = true;
      return;
    }
    container.hidden = false;
    if (!state || state.status === "loading") {
      container.replaceChildren(element("p", copy.runHistoryLoading));
      return;
    }
    if (state.status === "error") {
      const retryButton = element("button", copy.retry);
      retryButton.type = "button";
      retryButton.addEventListener("click", () => {
        expandedAgents.add(agentId);
        void loadAgentRuns(agentId);
      });
      container.replaceChildren(element("p", copy.runHistoryError), retryButton);
      return;
    }
    container.replaceChildren(...runRows(state.runs));
    if (state.next != null) {
      container.append(element("p", copy.runHistoryMore));
    }
  }

  async function loadAgentRuns(agentId) {
    if (!canReadRuns) return;
    agentRuns.set(agentId, { status: "loading" });
    render();
    try {
      const page = await api.agentRuns(agentId);
      agentRuns.set(agentId, {
        status: "loaded",
        runs: Array.isArray(page?.runs) ? page.runs : [],
        next: page?.next_after_sequence ?? null,
      });
    } catch {
      agentRuns.set(agentId, { status: "error" });
    }
    render();
  }

  function renderAgents(session) {
    const agents = session.agents;
    if (!agents || agents.total === 0) return null;
    const group = section("agents", agents.total, true);
    const list = element("ul", null, "trace-list");
    for (const agent of agents.items) {
      const row = element("li");
      const head = element("div", null, "trace-title");
      head.append(
        element("strong", agent.name || message("agent", { id: agent.id.slice(0, 8) })),
        element("span", label(agent.status), "status"),
      );
      row.append(head, metadata([
        agent.parent_id ? message("parent", { id: agent.parent_id.slice(0, 8) }) : null,
        agent.profile ? `${copy.profile}: ${agent.profile}` : null,
        agent.model ? `${copy.model}: ${agent.model}` : null,
        metric("duration", agent.elapsed_seconds),
        tokens({ total_tokens: agent.total_tokens }),
        agent.workers ? message("workers", { count: numbers.format(agent.workers + 1) }) : null,
        message("currentTurn", { count: numbers.format(agent.current_turn) }),
        agent.current_tool ? `${copy.currentTool}: ${agent.current_tool}` : null,
        retry(agent.retry_wait),
        agent.background ? copy.background : copy.foreground,
        agent.dedicated_worktree ? copy.dedicatedWorktree : null,
        agent.worktree_branch ? `${copy.worktree}: ${agent.worktree_branch}` : null,
      ]));
      const runs = element("div", null, "agent-runs");
      if (canReadRuns) {
        const button = element("button", expandedAgents.has(agent.id) ? copy.hideRunHistory : copy.runHistory);
        button.type = "button";
        button.addEventListener("click", () => {
          if (expandedAgents.has(agent.id)) {
            expandedAgents.delete(agent.id);
            render();
          } else {
            expandedAgents.add(agent.id);
            if (!agentRuns.has(agent.id)) void loadAgentRuns(agent.id);
            else render();
          }
        });
        row.append(button);
      } else {
        row.append(element("span", copy.unavailableOnHost, "metadata"));
      }
      renderAgentRuns(agent.id, runs);
      row.append(runs);
      list.append(row);
    }
    group.append(list);
    boundedNote(group, agents);
    return group;
  }

  function renderTasks(session) {
    const rows = session.tasks;
    if (!rows || rows.total === 0) return null;
    const group = section("tasks", rows.total, true);
    const list = element("ul", null, "trace-list");
    for (const task of rows.items) {
      const row = element("li");
      const head = element("div", null, "trace-title");
      head.append(
        element("strong", message("task", { id: task.id.slice(0, 8) })),
        element("span", label(task.status), "status"),
      );
      row.append(head, metadata([
        metric("duration", task.elapsed_seconds),
        task.profile ? `${copy.profile}: ${task.profile}` : null,
        task.failure_domain ? label(task.failure_domain) : null,
        task.exit_code == null ? null : message("exitCode", { code: numbers.format(task.exit_code) }),
      ]));
      list.append(row);
    }
    group.append(list);
    boundedNote(group, rows);
    return group;
  }

  function renderEvents(session) {
    const rows = session.events;
    if (!rows || rows.total === 0) return null;
    const group = section("events", rows.total, false);
    const list = element("ul", null, "trace-list");
    for (const event of rows.items) {
      const row = element("li");
      const head = element("div", null, "trace-title");
      head.append(
        element("strong", event.title || event.kind || copy.event),
        element("span", label(event.delivery_state), "status"),
      );
      row.append(head, metadata([
        event.source ? `${copy.source}: ${sourceLabel(event.source)}` : null,
        event.priority ? `${copy.priority}: ${label(event.priority)}` : null,
        event.requires_user_action ? copy.requiresAction : null,
        event.merge_count > 1 ? message("mergeCount", { count: numbers.format(event.merge_count) }) : null,
        event.kind,
        time(event.created_at),
      ]));
      list.append(row);
    }
    group.append(list);
    boundedNote(group, rows);
    return group;
  }

  function genericGroup(key, rows, values, open) {
    if (!rows || rows.total === 0) return null;
    const group = section(key, rows.total, open);
    const list = element("ul", null, "trace-list");
    for (const item of rows.items) {
      const [title, status, ...metadataValues] = values(item);
      const row = element("li");
      const head = element("div", null, "trace-title");
      head.append(element("strong", title), element("span", status, "status"));
      row.append(head, metadata(metadataValues));
      list.append(row);
    }
    group.append(list);
    boundedNote(group, rows);
    return group;
  }

  function renderSession(snapshot) {
    const empty = byId("session-empty");
    workflowsSection.hidden = !snapshot;
    if (!snapshot) {
      cancelApproval();
      empty.textContent = copy.choose;
      trace.replaceChildren();
      workflowsList.replaceChildren();
      return;
    }
    const expanded = new Map(Array.from(trace.children, (group) => [group.dataset.group, group.open]));
    const focused = document.activeElement?.parentElement?.dataset.group;
    const sections = [
      renderTeams(snapshot),
      renderTasks(snapshot),
      renderAgents(snapshot),
      genericGroup("tools", snapshot.tools, (tool) => [
        tool.name || copy.tool, label(tool.status), time(tool.started_at_ms),
        metric("duration", tool.duration_ms == null ? null : tool.duration_ms / 1000),
      ], false),
      genericGroup("artifacts", snapshot.artifacts, (artifact) => [
        artifact.title || label(artifact.kind), label(artifact.kind),
        metric("changes", artifact.item_count), time(artifact.created_at * 1000),
      ], false),
      renderEvents(snapshot),
    ].filter(Boolean);
    for (const sectionNode of sections) sectionNode.open = expanded.get(sectionNode.dataset.group) ?? sectionNode.open;
    trace.replaceChildren(...sections);
    if (focused) {
      (sections.find((sectionNode) => sectionNode.dataset.group === focused)?.querySelector("summary") ?? byId("session-heading")).focus();
    }
    empty.textContent = sections.length ? "" : copy.empty;
    renderWorkflows();
  }

  function workflowRows(runs) {
    if (!runs || runs.total === 0) return [element("p", copy.workflowsEmpty)];
    const list = element("ul", null, "trace-list");
    for (const run of runs.items) {
      const row = element("li");
      const head = element("div", null, "trace-title");
      head.append(
        element("strong", run.definition_id || message("workflow", { id: run.id.slice(0, 8) })),
        element("span", label(run.status), "status"),
      );
      row.append(head, metadata([
        time(run.created_at_ms),
        run.finished_at_ms == null ? null : time(run.finished_at_ms),
        message("workflowNodes", {
          completed: numbers.format(run.nodes_completed),
          failed: numbers.format(run.nodes_failed + run.nodes_cancelled),
          running: numbers.format(run.nodes_running),
          pending: numbers.format(run.nodes_pending),
        }),
        tokens(run.usage),
        run.acknowledged ? copy.acknowledged : copy.notAcknowledged,
      ]));
      list.append(row);
    }
    return [list];
  }

  function renderWorkflows() {
    workflowsHeading.textContent = copy.workflows;
    loadWorkflowsButton.textContent = workflows?.status === "loading" ? copy.workflowsLoading : copy.loadWorkflows;
    loadWorkflowsButton.disabled = !canReadWorkflows || workflows?.status === "loading";
    loadWorkflowsButton.setAttribute("aria-disabled", String(loadWorkflowsButton.disabled));
    if (!canReadWorkflows) {
      workflowsFeedback.hidden = false;
      workflowsFeedback.textContent = copy.unavailableOnHost;
      workflowsList.replaceChildren();
      return;
    }
    if (!workflows) {
      workflowsFeedback.hidden = true;
      workflowsFeedback.textContent = "";
      workflowsList.replaceChildren();
      return;
    }
    if (workflows.status === "loading") {
      workflowsFeedback.hidden = false;
      workflowsFeedback.textContent = copy.workflowsLoading;
      workflowsList.replaceChildren();
      return;
    }
    if (workflows.status === "error") {
      workflowsFeedback.hidden = false;
      workflowsFeedback.textContent = copy.workflowsError;
      workflowsList.replaceChildren();
      return;
    }
    workflowsFeedback.hidden = true;
    workflowsFeedback.textContent = "";
    workflowsList.replaceChildren(...workflowRows(workflows.runs));
    if (workflows.runs?.total > workflows.runs?.items?.length) {
      workflowsList.append(element("p", message("shown", {
        shown: numbers.format(workflows.runs.items.length),
        total: numbers.format(workflows.runs.total),
      })));
    }
  }

  async function loadWorkflows() {
    if (!canReadWorkflows || workflows?.status === "loading") return;
    workflows = { status: "loading" };
    renderWorkflows();
    try {
      const result = await api.workflows();
      workflows = { status: "loaded", runs: result?.runs ?? { total: 0, items: [] } };
    } catch {
      workflows = { status: "error" };
    }
    renderWorkflows();
  }

  function showFeedback(key) {
    feedbackKey = flash ?? key;
    feedback.hidden = !feedbackKey;
    feedback.textContent = feedbackKey ? copy[feedbackKey] : "";
    refreshButton.hidden = !api || !["denied", "unavailable", "navigationFailed", "approvalStale", "approvalFailed"].includes(feedbackKey);
  }

  function render() {
    document.documentElement.lang = locale;
    document.title = copy.heading;
    byId("session-heading").textContent = copy.session;
    refreshButton.textContent = refreshing ? copy.refreshing : copy.refresh;
    refreshButton.setAttribute("aria-disabled", String(refreshing));
    showFeedback(feedbackKey);
    byId("attention").hidden = !snapshot;
    byId("session").hidden = !snapshot;
    if (snapshot) {
      renderAttention(snapshot.attention);
      renderSession(snapshot.session);
    } else {
      attentionItems.replaceChildren();
      trace.replaceChildren();
      workflowsSection.hidden = true;
      attentionKey = undefined;
    }
  }

  function setLocale(language) {
    const next = language?.toLowerCase().startsWith("zh") ? "zh-CN" : "en";
    if (locale === next) return;
    locale = next;
    copy = ACTIVITY_STRINGS[locale === "zh-CN" ? "zh" : "en"];
    numbers = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 });
    dates = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" });
    render();
  }

  async function refresh() {
    if (!api || refreshing) return;
    flash = null;
    refreshing = true;
    refreshButton.textContent = copy.refreshing;
    refreshButton.setAttribute("aria-disabled", "true");
    try {
      snapshot = await api.read();
      feedbackKey = snapshot ? null : "workspace";
    } catch (error) {
      snapshot = null;
      feedbackKey = error.message === "runtimeActivityDenied" || error.message === "runtimeActivityScopeDenied"
        ? "denied" : "unavailable";
    } finally {
      refreshing = false;
      render();
    }
  }

  setLocale(window.willdeep?.getContext().locale || navigator.language);
  if (!api) {
    showFeedback("unavailable");
    return;
  }
  refreshButton.addEventListener("click", refresh);
  loadWorkflowsButton.addEventListener("click", () => { void loadWorkflows(); });
  approvalConfirmAllow.addEventListener("click", () => { void submitApproval(); });
  approvalConfirmDeny.addEventListener("click", () => { void submitApproval(); });
  approvalConfirmCancel.addEventListener("click", cancelApproval);
  window.addEventListener("willdeep:context-changed", (event) => {
    setLocale(event.detail.locale);
    if (feedbackKey === "loading") void refresh();
  });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) void refresh();
  });
  window.setInterval(() => {
    if (!document.hidden) void refresh();
  }, REFRESH_MS);
  if (window.willdeep.getContext().locale) void refresh();
})();
