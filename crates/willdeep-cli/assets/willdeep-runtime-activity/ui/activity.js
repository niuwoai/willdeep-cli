"use strict";

(() => {
  const REFRESH_MS = 12_000;
  const api = window.willdeep?.runtimeActivity;
  const byId = (id) => document.getElementById(id);
  const refreshButton = byId("refresh");
  const feedback = byId("feedback");
  const attentionItems = byId("attention-items");
  const trace = byId("trace");
  let locale;
  let copy;
  let numbers;
  let dates;
  let snapshot;
  let feedbackKey = "loading";
  let refreshing = false;
  let attentionKey;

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

  function time(value) {
    const date = new Date(value);
    return value == null || Number.isNaN(date.getTime()) ? null : dates.format(date);
  }

  function metric(key, value) {
    return value == null ? null : message(key, { count: numbers.format(value) });
  }

  function countHeading(node, text, total) {
    node.replaceChildren(document.createTextNode(text), element("span", numbers.format(total), "count"));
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
      const statuses = element("div", null, "statuses");
      for (const status of item.statuses) statuses.append(element("span", label(status), "status"));
      details.append(statuses);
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
      row.append(details, button);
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

  function renderSession(session) {
    const empty = byId("session-empty");
    if (!session) {
      empty.textContent = copy.choose;
      trace.replaceChildren();
      return;
    }
    const groups = [
      ["tasks", session.tasks, (task) => [
        message("task", { id: task.id.slice(0, 8) }), label(task.status),
        metric("duration", task.elapsed_seconds), task.failure_domain && label(task.failure_domain),
      ]],
      ["agents", session.agents, (agent) => [
        agent.name || message("agent", { id: agent.id.slice(0, 8) }), label(agent.status),
        metric("duration", agent.elapsed_seconds), metric("tokens", agent.total_tokens),
        agent.workers ? metric("workers", agent.workers + 1) : null,
      ]],
      ["tools", session.tools, (tool) => [
        tool.name || copy.tool, label(tool.status), time(tool.started_at_ms),
        metric("duration", tool.duration_ms == null ? null : tool.duration_ms / 1000),
      ]],
      ["artifacts", session.artifacts, (artifact) => [
        artifact.title || label(artifact.kind), label(artifact.kind),
        metric("changes", artifact.item_count), time(artifact.created_at * 1000),
      ]],
      ["events", session.events, (event) => [
        event.title || event.kind || copy.event, label(event.delivery_state),
        event.title ? event.kind : null, time(event.created_at),
      ]],
    ];
    const expanded = new Map(Array.from(trace.children, (group) => [group.dataset.group, group.open]));
    const focused = document.activeElement?.parentElement?.dataset.group;
    const sections = groups.filter(([, rows]) => rows.total > 0).map(([key, rows, values]) => {
      const group = element("details");
      group.dataset.group = key;
      group.open = expanded.get(key) ?? (key === "tasks" || key === "agents");
      const header = element("summary");
      countHeading(header, copy[key], rows.total);
      const list = element("ul", null, "trace-list");
      for (const item of rows.items) {
        const [title, status, ...metadata] = values(item);
        const row = element("li");
        const head = element("div", null, "trace-title");
        head.append(element("strong", title), element("span", status, "status"));
        const detail = element("div", null, "metadata");
        for (const value of metadata.filter(Boolean)) detail.append(element("span", value));
        row.append(head, detail);
        list.append(row);
      }
      group.append(header, list);
      if (rows.total > rows.items.length) {
        group.append(element("p", message("shown", {
          shown: numbers.format(rows.items.length), total: numbers.format(rows.total),
        })));
      }
      return group;
    });
    trace.replaceChildren(...sections);
    if (focused) {
      (sections.find((section) => section.dataset.group === focused)?.querySelector("summary") ?? byId("session-heading")).focus();
    }
    empty.textContent = sections.length ? "" : copy.empty;
  }

  function showFeedback(key) {
    feedbackKey = key;
    feedback.hidden = !key;
    feedback.textContent = key ? copy[key] : "";
    refreshButton.hidden = !api || !["denied", "unavailable", "navigationFailed"].includes(key);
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
