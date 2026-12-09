(() => {
  const { locale, SOURCES, WEEK, AGENT_PERIODS, DEFAULT_AGENT_PERIOD, today, monthOf, changeMonth, weekOffset,
    datesBetween, requestRange, fullDate, monthDate, weekday, query, formatNumber } = tokenStats;
  const finishedDate = new Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeStyle: 'short' });
  const MS_PER_SECOND = 1000;
  const SECONDS_PER_MINUTE = 60;
  const MINUTES_PER_HOUR = 60;
  const COST_FRACTION_DIGITS = 6;
  const MIN_VISIBLE_COST_USD = 10 ** -COST_FRACTION_DIGITS;
  const usd = new Intl.NumberFormat(locale, { style: 'currency', currency: 'USD', currencyDisplay: 'code', maximumFractionDigits: COST_FRACTION_DIGITS });
  const EXECUTION_STATUSES = new Set(['completed', 'partial', 'blocked', 'cancelled', 'failed', 'timed_out', 'interrupted']);
  const EXECUTION_FAILURES = new Set(['execution_timeout', 'model_timeout', 'model_internal', 'model_rate_limit', 'model_auth', 'model_network', 'model_response', 'model_configuration', 'tool_failure', 'local_state', 'verification_failed']);
  const shortDate = new Intl.DateTimeFormat(locale, { month: 'long', day: 'numeric', timeZone: 'UTC' });
  const HEAT_LEVELS = 4;
  const TOOLTIP_GAP = 8;
  const percent = new Intl.NumberFormat(locale, { style: 'percent', maximumFractionDigits: 1 });
  const t = (key, values = {}) => strings[key].replace(/\{(\w+)\}/g, (_, name) => values[name]);
  const num = (value, exact = false) => Number.isFinite(value) ? formatNumber(value, exact) : t('dash');
  function amount(value) {
    const visible = num(value);
    const exact = num(value, true);
    if (visible === exact) return visible;
    const short = node('span', '', visible);
    short.setAttribute('aria-hidden', 'true');
    const display = node('span', '', short, node('span', 'sr-only', exact));
    display.title = exact;
    return display;
  }

  function duration(ms) {
    if (!Number.isFinite(ms)) return t('dash');
    if (ms > 0 && ms < MS_PER_SECOND) return t('subsecond');
    const seconds = Math.floor(ms / MS_PER_SECOND);
    const minutes = Math.floor(seconds / SECONDS_PER_MINUTE);
    const hours = Math.floor(minutes / MINUTES_PER_HOUR);
    const value = hours ? t('hoursMinutes', { hours: num(hours), minutes: num(minutes % MINUTES_PER_HOUR) })
      : minutes ? t('minutesSeconds', { minutes: num(minutes), seconds: num(seconds % SECONDS_PER_MINUTE) })
      : t('seconds', { seconds: num(seconds) });
    return Object.assign(node('span', 'execution-value', value), { title: t('milliseconds', { ms: num(ms, true) }) });
  }
  const rate = (value) => Number.isFinite(value) ? percent.format(value) : t('dash');
  const speedNumber = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 });
  // Aggregate cost: show the estimated amount when at least one call is priced,
  // "unpriced" when calls exist but none priced, "—" when there are no calls.
  const cost = (totals) => {
    if (!totals?.calls) return t('dash');
    const value = totals.estimated_usd;
    if (!Number.isFinite(value)) return t('unpriced');
    const text = value > 0 && value < MIN_VISIBLE_COST_USD
      ? t('executionTinyCost', { amount: usd.format(MIN_VISIBLE_COST_USD) })
      : usd.format(value);
    return executionCoverage(text, totals.priced_calls, totals.calls);
  };
  function executionCoverage(value, count, calls) {
    if (!(count < calls)) return value;
    const label = t('executionCallCoverage', { known: num(count, true), total: num(calls, true) });
    const marker = node('small', 'muted', t('executionPartial'));
    marker.title = label;
    marker.setAttribute('aria-label', label);
    return node('span', 'execution-metric', value, marker);
  }

  function executionCost(usage) {
    const value = usage?.estimated_usd;
    if (!Number.isFinite(value)) return t(usage?.token_calls > 0 ? 'unpriced' : 'dash');
    const text = value > 0 && value < MIN_VISIBLE_COST_USD
      ? t('executionTinyCost', { amount: usd.format(MIN_VISIBLE_COST_USD) }) : usd.format(value);
    return executionCoverage(text, usage.priced_calls, usage.calls);
  }

  function executionFailure(run) {
    if (run.status === 'timed_out') return t('execution_timeout');
    if (run.status !== 'failed') return t('dash');
    return t(EXECUTION_FAILURES.has(run.failure_reason) ? run.failure_reason : 'executionReasonUnavailable');
  }

  const byId = (id) => document.getElementById(id);
  const content = byId('content');
  const status = byId('status');
  let currentDay = today();
  const state = { view: 'overview', source: 'all', month: monthOf(currentDay), date: currentDay,
    agentRange: DEFAULT_AGENT_PERIOD, mode: 'heat', texture: false, sequence: 0, result: null };

  function node(tag, className, ...children) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    element.append(...children);
    return element;
  }

  function button(label, action, className) {
    const element = node('button', className, label);
    element.type = 'button';
    element.addEventListener('click', action);
    return element;
  }

  function region(heading, ...children) {
    const title = node('h2', '', heading);
    title.tabIndex = -1;
    return node('section', '', node('div', 'section-head', title), ...children);
  }

  function metric(label, value, extra) {
    const element = node('div', 'metric', node('dt', '', t(label)), node('dd', '', value));
    if (extra) element.lastElementChild.append(node('small', '', extra));
    return element;
  }

  function metrics(...items) { return node('dl', 'panel metrics', ...items); }
  function notice(text) { return node('p', 'notice', text); }
  const emptyText = () => t(state.source === 'all' ? 'empty' : 'filteredEmpty');

  function table(heading, columns, rows) {
    const header = columns.map((key) => node('th', '', t(key)));
    header.forEach((cell) => { cell.scope = 'col'; });
    const body = rows.map((row) => {
      const first = node('th', '', row[0]);
      first.scope = 'row';
      return node('tr', '', first, ...row.slice(1).map((value) => node('td', '', value)));
    });
    const scroller = node('div', 'scroll table-box', node('table', '',
      node('thead', '', node('tr', '', ...header)), node('tbody', '', ...body)));
    scroller.tabIndex = 0;
    scroller.setAttribute('role', 'region');
    scroller.setAttribute('aria-label', heading);
    return scroller;
  }

  const indexDays = (response) => new Map(response.days.map(({ date, totals }) => [date, totals]));
  function dayReadout(date, totals) {
    if (!totals?.calls && totals?.tokens == null) return t('missingReadout', { date: fullDate(date), state: t('none') });
    if (totals?.tokens == null) return t('missingReadout', { date: fullDate(date), state: t('unknownUsage') }) +
      '，' + t('readoutTail', { sessions: num(totals.sessions, true), cost: cost(totals) });
    return t('readout', { date: fullDate(date), tokens: num(totals.tokens, true), sessions: num(totals.sessions, true), cost: cost(totals) });
  }

  function openDay(date) {
    state.date = date;
    state.month = monthOf(date);
    go('day');
  }

  function dayList(response, days) {
    return table(t('activity'), ['date', 'tokens', 'sessions', 'cost'], days.map((date) => {
      const totals = response.get(date);
      const tokens = totals?.tokens == null ? t(totals?.calls ? 'unknownUsage' : 'none') : amount(totals.tokens);
      return [button(fullDate(date), () => openDay(date)), tokens, amount(totals?.sessions), cost(totals)];
    }));
  }

  function wireDateKeys(container, columns, columnMajor) {
    const cells = Array.from(container.querySelectorAll('button[data-date]:not(:disabled)'));
    const deltas = columnMajor ? { ArrowLeft: -columns, ArrowRight: columns, ArrowUp: -1, ArrowDown: 1 }
      : { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -columns, ArrowDown: columns };
    const startCell = cells.find((cell) => cell.dataset.date === state.date) || cells.at(-1);
    if (startCell) startCell.tabIndex = 0;
    container.addEventListener('focusin', (event) => {
      if (!cells.includes(event.target)) return;
      for (const cell of cells) cell.tabIndex = cell === event.target ? 0 : -1;
    });
    container.addEventListener('keydown', (event) => {
      const index = cells.indexOf(event.target);
      if (index === -1 || !(event.key in deltas || ['Home', 'End'].includes(event.key))) return;
      event.preventDefault();
      if (columnMajor) {
        const row = weekOffset(cells[index].dataset.date);
        if ((event.key === 'ArrowUp' && row === 0) || (event.key === 'ArrowDown' && row === WEEK - 1)) return;
      }
      const target = event.key === 'Home' ? cells[0] : event.key === 'End' ? cells.at(-1) : cells[index + deltas[event.key]];
      target?.focus();
    });
  }

  function activityFacts(day, exact = false) {
    const totals = day?.totals;
    if (!totals?.calls) return [t('none')];
    const facts = [t('hoverCalls', { count: num(totals.calls, exact) })];
    facts.push(totals.tokens == null ? t('unknownUsage') : t('hoverTokens', {
      count: num(totals.tokens, exact),
    }));
    if (state.source === 'all') {
      for (const source of SOURCES.slice(1)) {
        const count = day.source_calls?.[source];
        if (count > 0) facts.push(t('hoverSource', { source: t(source), count: num(count, exact) }));
      }
    }
    if (totals.cache_rate != null) facts.push(t('hoverCache', { rate: rate(totals.cache_rate) }));
    return facts;
  }

  function positionActivityTooltip(tooltip, cell) {
    const anchor = cell.getBoundingClientRect();
    const { width, height } = tooltip.getBoundingClientRect();
    const left = Math.max(TOOLTIP_GAP, Math.min(anchor.left + (anchor.width - width) / 2,
      document.documentElement.clientWidth - width - TOOLTIP_GAP));
    const above = anchor.top - height - TOOLTIP_GAP;
    tooltip.style.left = `${left}px`;
    const below = anchor.bottom + TOOLTIP_GAP;
    const top = above >= TOOLTIP_GAP ? above : Math.min(below, document.documentElement.clientHeight - height - TOOLTIP_GAP);
    tooltip.style.top = `${Math.max(TOOLTIP_GAP, top)}px`;
  }

  function heatmap(response, days, max) {
    const initialOffset = weekOffset(days[0]);
    const weeks = Math.ceil((initialOffset + days.length) / WEEK);
    const step = Math.max(1, Math.ceil(max / HEAT_LEVELS));
    const grid = node('div', 'heat');
    grid.style.setProperty('--weeks', weeks);
    const scroller = node('div', 'scroll heat-scroll', grid);
    const tooltip = node('div', 'activity-tooltip');
    tooltip.setAttribute('aria-hidden', 'true');
    tooltip.hidden = true;
    let hovered = null;
    let focused = null;
    const syncTooltip = () => {
      const cell = hovered ?? focused;
      tooltip.hidden = !cell;
      if (!cell) return;
      const date = cell.dataset.date;
      const heading = shortDate.format(new Date(`${date}T00:00:00Z`));
      tooltip.replaceChildren(node('strong', '', heading), ...activityFacts(response.get(date))
        .map((fact) => node('span', '', t('hoverJoin'), fact)));
      positionActivityTooltip(tooltip, cell);
    };
    scroller.addEventListener('scroll', () => {
      hovered = null;
      if (focused) {
        const cell = focused.getBoundingClientRect();
        const bounds = scroller.getBoundingClientRect();
        if (cell.left < bounds.left || cell.right > bounds.right) focused = null;
      }
      syncTooltip();
    });
    grid.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && !tooltip.hidden) {
        event.stopPropagation();
        hovered = focused = null;
        syncTooltip();
      }
    });
    let lastMonth = '';
    const specialLevels = new Set(['none']);
    days.forEach((date, index) => {
      const offset = initialOffset + index;
      const column = Math.floor(offset / WEEK) + 1;
      const month = monthOf(date);
      if (month !== lastMonth) {
        lastMonth = month;
        const label = node('span', 'heat-label', t('localMonth', { month: num(Number(date.slice(5, 7))) }));
        label.style.gridArea = `${WEEK + 1} / ${column} / auto / span ${Math.min(2, weeks - column + 1)}`;
        grid.append(label);
      }
      const day = response.get(date);
      const tokens = day?.totals.tokens;
      const level = tokens == null ? (day?.totals.calls ? 'unknown' : 'none') : tokens === 0 ? 'zero' : Math.ceil(tokens / step);
      if (typeof level === 'string') specialLevels.add(level);
      const cell = button('', () => openDay(date));
      cell.setAttribute('aria-label', [fullDate(date), ...activityFacts(day, true)].join(t('hoverJoin')));
      cell.tabIndex = -1;
      cell.dataset.level = level;
      cell.dataset.date = date;
      cell.style.gridArea = `${offset % WEEK + 1} / ${column}`;
      cell.append(node('span', 'mark'));
      cell.addEventListener('pointerenter', (event) => {
        if (event.pointerType === 'touch') return;
        hovered = cell;
        syncTooltip();
      });
      cell.addEventListener('pointerleave', () => { hovered = null; syncTooltip(); });
      cell.addEventListener('focus', () => { focused = cell; hovered = null; syncTooltip(); });
      cell.addEventListener('blur', () => { focused = null; syncTooltip(); });
      grid.append(cell);
    });
    wireDateKeys(grid, WEEK, true);
    const legend = node('figcaption', 'legend muted');
    for (const [level, label] of [['none', 'none'], ['unknown', 'unknownUsage'], ['zero', 'zero']]) {
      if (!specialLevels.has(level)) continue;
      const item = node('span', 'legend-item', node('span', 'mark'), t(label));
      item.dataset.level = level;
      legend.append(item);
    }
    if (max > 0) {
      const ramp = node('span', 'legend-ramp', t('low'));
      for (let level = 1; (level - 1) * step < max; level++) {
        const mark = node('span', 'mark');
        mark.dataset.level = level;
        mark.title = t('band', { start: num((level - 1) * step + 1, true), end: num(Math.min(level * step, max), true) });
        ramp.append(mark);
      }
      ramp.append(t('high'));
      legend.append(ramp);
    }
    requestAnimationFrame(() => { scroller.scrollLeft = scroller.scrollWidth; });
    return node('figure', state.texture ? 'textured' : '', scroller, tooltip, legend,
      node('p', 'sr-only', t('heatHelp')));
  }

  function overview(response, range) {
    const days = datesBetween(range.start, range.end);
    const indexed = indexDays(response);
    const known = response.days.filter(({ totals }) => Number.isFinite(totals.tokens));
    const peak = known.reduce((best, entry) => !best || entry.totals.tokens > best.totals.tokens ? entry : best, null);
    const chart = region(t('activity'));
    chart.className = 'activity';
    const sources = node('div', 'activity-controls');
    sources.setAttribute('role', 'group');
    sources.setAttribute('aria-label', t('source'));
    for (const source of SOURCES) {
      const control = button(t(source === 'all' ? 'allActivity' : source), () => {
        if (state.source === source) return;
        state.source = source;
        load({ focus: control.id });
      });
      control.id = `activity-source-${source}`;
      control.setAttribute('aria-pressed', String(source === state.source));
      sources.append(control);
    }
    const modes = node('div', 'modes activity-controls');
    for (const mode of ['heat', 'table', 'texture']) {
      const control = button(t(mode), () => {
        if (mode === 'texture') state.texture = !state.texture;
        else state.mode = mode;
        renderResult(response, range);
        byId(`mode-${mode}`)?.focus();
      });
      control.id = `mode-${mode}`;
      control.setAttribute('aria-pressed', String(mode === 'texture' ? state.texture : state.mode === mode));
      control.hidden = mode === 'texture' && state.mode !== 'heat';
      modes.append(control);
    }
    chart.firstElementChild.append(node('div', 'activity-toolbar', sources, modes));
    const activityDays = new Map(response.days.map((day) => [day.date, day]));
    chart.append(state.mode === 'table' ? node('div', 'panel', dayList(indexed, days))
      : heatmap(activityDays, days, peak?.totals.tokens ?? 0));
    const totals = response.totals;
    return [metrics(metric('tokens', amount(totals.tokens)), metric('peak', amount(peak?.totals.tokens), peak && fullDate(peak.date)),
      metric('active_days', amount(totals.active_days)), metric('sessions', amount(totals.sessions))), chart];
  }

  function calendar(response, range) {
    const indexed = indexDays(response);
    const days = datesBetween(range.start, range.end);
    const heading = monthDate(range.start);
    const section = region(heading);
    const actions = node('div', 'month-actions');
    for (const [label, delta] of [['previous', -1], ['current', 0], ['next', 1]]) {
      const control = button(t(label), () => {
        state.month = delta ? changeMonth(state.month, delta) : monthOf(currentDay);
        load({ focus: `month-${label}` });
      });
      control.id = `month-${label}`;
      control.disabled = delta >= 0 && state.month >= monthOf(currentDay);
      actions.append(control);
    }
    section.firstElementChild.append(actions);
    const offset = weekOffset(range.start);
    const headings = Array.from({ length: WEEK }, (_, index) => {
      const label = weekday(tokenStats.addDays(range.start, index - offset));
      const cell = node('th', '', label);
      cell.scope = 'col';
      return cell;
    });
    const body = node('tbody');
    for (let start = -offset; start < days.length; start += WEEK) {
      const row = node('tr');
      for (let column = 0; column < WEEK; column++) {
        const date = days[start + column];
        const totals = indexed.get(date);
        const cell = node('td');
        if (date) {
          const dayNumber = num(Number(date.slice(-2)));
          const control = button('', () => openDay(date), 'month-day');
          control.tabIndex = -1;
          control.dataset.date = date;
          control.disabled = date > currentDay;
          control.setAttribute('aria-label', dayReadout(date, totals));
          control.setAttribute('aria-pressed', String(date === state.date));
          if (date === currentDay) {
            control.classList.add('today');
            control.setAttribute('aria-current', 'date');
          }
          const tokens = totals?.tokens == null ? t('dash') : t('tokenAmount', { value: num(totals.tokens) });
          const sessionCount = !totals?.calls ? t('dash') : t('sessionAmount', { value: num(totals.sessions) });
          control.title = dayReadout(date, totals);
          control.append(node('strong', '', dayNumber), node('span', 'month-tokens', tokens),
            node('span', '', sessionCount), node('span', '', cost(totals)));
          cell.append(control);
        }
        row.append(cell);
      }
      body.append(row);
    }
    const grid = node('table', 'month-grid', node('thead', '', node('tr', '', ...headings)), body);
    grid.setAttribute('aria-label', heading);
    wireDateKeys(grid, WEEK, false);
    section.append(node('div', 'panel', grid));
    const totals = response.totals;
    return [metrics(metric('monthly', amount(totals.tokens)), metric('sessions', amount(totals.sessions)),
      metric('calls', amount(totals.calls)), metric('cost', cost(totals))), section];
  }

  const groupName = (group) => node('span', 'identity', group.model || t('modelUnknown'),
    node('small', 'muted identity', group.provider || t('providerUnknown')));

  function profileAverage(value, samples, total, format) {
    if (!Number.isFinite(value)) return t('dash');
    const formatted = format(value);
    return samples < total ? node('span', '', formatted, node('small', 'muted profile-samples',
      t('executionCoverage', { count: num(samples), total: num(total) }))) : formatted;
  }

  function inferenceSpeed(totals, phase) {
    const value = totals[`${phase}_tps`];
    const samples = totals[`${phase}_calls`];
    const known = Number.isFinite(value) && value >= 0 && samples > 0;
    return node('span', 'inference-speed', known ? speedNumber.format(value) : t('dash'),
      node('small', 'muted', known ? t('speedCoverage', { known: num(samples), calls: num(totals.calls) }) : t('speedUnknown')));
  }

  function profileReport(profiles) {
    const rows = profiles.map((row) => [
      node('span', 'profile-id', row.profile || t('unknownProfile')), amount(row.runs), amount(row.completed),
      rate(row.completion_rate), profileAverage(row.average_elapsed_ms, row.elapsed_samples, row.runs, duration),
      profileAverage(row.average_tokens, row.token_samples, row.runs, (value) => amount(Math.round(value))),
    ]);
    const report = table(t('profileReport'), ['agentProfile', 'executionCount', 'profileCompleted', 'completionRate',
      'averageElapsed', 'averageTokens'], rows);
    report.classList.add('execution-table', 'profile-table');
    return [node('h3', 'execution-subheading', t('profileReport')), notice(t('profileHelp')), node('div', 'panel', report)];
  }

  function executionSection(response) {
    const section = region(t('subagents'));
    const report = response.executions;
    if (!report) {
      section.append(node('div', 'panel', notice(t('executionUnavailable'))));
      return section;
    }
    const { summary, runs } = report;
    if (!runs.length) {
      section.append(node('div', 'panel', notice(t('noAgents'))));
      if (response.agents.length) section.append(notice(t('legacyExecutionHelp')));
      return section;
    }
    const samples = (count, total) => count < total
      ? t('executionCoverage', { count: num(count), total: num(total) }) : null;
    section.append(metrics(
      metric('completedRuns', amount(summary.completed)),
      metric('medianTurns', amount(summary.median_turns), samples(summary.turn_samples, summary.completed)),
      metric('compressionCount', amount(summary.compressions), samples(summary.compression_samples, runs.length)),
      metric('elapsedTotal', duration(summary.elapsed_ms), samples(summary.elapsed_samples, runs.length)),
    ), notice(t('executionHelp')));
    if (report.profiles?.length) section.append(...profileReport(report.profiles));
    section.append(node('h3', 'execution-subheading', t('executionDetails')), notice(t('executionCostHelp')));
    const rows = runs.map((run) => {
      const title = run.label || t('temporaryAgentName', { id: run.agent_id.slice(0, 8) });
      const date = new Date(run.finished_at_ms);
      const finished = node('time', '', finishedDate.format(date));
      finished.dateTime = date.toISOString();
      const identity = node('span', 'execution-identity', title, node('small', 'muted', finished));
      if (run.model) identity.append(node('small', 'muted', run.model));
      const profile = node('span', 'profile-id', run.profile || t('unknownProfile'));
      const outcome = EXECUTION_STATUSES.has(run.status) ? run.status : 'dash';
      const usage = run.usage;
      const tokens = Number.isFinite(usage?.total_tokens)
        ? executionCoverage(amount(usage.total_tokens), usage.token_calls, usage.calls) : t('dash');
      return [identity, profile, node('span', 'execution-value', t(outcome)), executionFailure(run), amount(run.turns),
        amount(run.compressions), duration(run.elapsed_ms), tokens, executionCost(usage)];
    });
    const details = table(t('executionDetails'), ['agentTask', 'agentProfile', 'executionStatus', 'executionFailure',
      'executionTurns', 'compressionCount', 'executionElapsed', 'executionTokens', 'executionCost'], rows);
    details.classList.add('execution-table', 'execution-details');
    section.append(node('div', 'panel', details));
    return section;
  }

  const shortId = (value) => String(value || '').replace(/-/g, '').slice(0, 8) || t('dash');

  // Main-session versus delegated spend. Each row is one parent session; the
  // agent table beneath lists the delegated runs with their retained labels.
  function sessionUsageSection(sessions) {
    const section = region(t('sessionUsage'));
    if (!sessions?.length) {
      section.append(node('div', 'panel', notice(t('noSessions'))));
      return section;
    }
    const shown = sessions.slice(0, 50);
    const summaryRows = shown.map((row) => [shortId(row.session), amount(row.main.total),
      amount(row.subagents.total), row.ratio == null ? t('dash') : `1 : ${row.ratio.toFixed(1)}`,
      amount(row.agents.length)]);
    const agentRows = [];
    for (const session of shown) {
      for (const agent of session.agents.slice(0, 20)) {
        agentRows.push([shortId(session.session), agent.label || shortId(agent.agent),
          agent.model || t('modelUnknown'), amount(agent.tokens.input), amount(agent.tokens.output),
          amount(agent.tokens.total)]);
      }
    }
    section.append(notice(t('sessionUsageHelp')));
    section.append(node('div', 'panel', table(t('sessionUsage'), ['sessionId', 'mainTokens',
      'subagentTokens', 'subagentRatio', 'agentCount'], summaryRows)));
    if (agentRows.length) {
      section.append(node('div', 'panel', table(t('sessionAgents'), ['sessionId', 'agentTask',
        'model', 'input', 'output', 'tokens'], agentRows)));
    }
    if (sessions.length > shown.length) section.append(notice(t('sessionUsageTruncated', { count: num(sessions.length - shown.length) })));
    return section;
  }

  const agents = (response) => [sessionUsageSection(response.sessions), executionSection(response)];

  const compressionLocation = (row) => t(row.subagent ? 'compSubagent' : 'compMain');
  const compressionOutcome = (outcome) => t({ ok: 'compOk', error: 'compError', cancelled: 'compCancelled' }[outcome] || 'dash');
  const COMPRESSION_PAGE_SIZE = 25;

  function compressionCalls(calls) {
    if (!calls.length) return t('compNoCalls');
    const models = [...new Set(calls.map((call) => call.model || t('modelUnknown')))];
    const details = node('details', '', node('summary', '', t('compRequests', { count: num(calls.length, true) })));
    const rows = calls.map((call) => node('li', 'identity', groupName(call),
      node('small', 'muted', compressionOutcome(call.outcome)),
      node('span', '', t('compCallTokens', { input: num(call.input_tokens, true), output: num(call.output_tokens, true) })),
      Number.isFinite(call.total_tokens) ? node('span', '', t('compCallTotal', { total: num(call.total_tokens, true) })) : ''));
    details.append(node('ul', 'compression-calls', ...rows));
    return node('div', 'identity', models.join(t('hoverJoin')), details);
  }

  function compressionSection(response) {
    const section = region(t('compressions'));
    const report = response.compressions;
    if (!report) {
      section.append(notice(t('compUnavailable')));
      return section;
    }
    const { operations, unlinked_calls: unlinked } = report;
    const reduced = operations.filter((row) => Number.isFinite(row.after_tokens) && row.after_tokens < row.before_tokens);
    const reducedSubagents = reduced.filter((row) => row.subagent).length;
    section.append(notice(t('compCounts', { main: num(report.main_count, true), subagent: num(report.subagent_count, true) })),
      notice(t('compSizesReduced', { main: num(reduced.length - reducedSubagents, true), subagent: num(reducedSubagents, true) })),
      notice(t('compHelp')));
    if (!operations.length) section.append(notice(t('compEmpty')));
    else {
      const pageCount = Math.ceil(operations.length / COMPRESSION_PAGE_SIZE);
      const list = node('div', 'panel');
      const pager = node('div', 'month-actions');
      const position = node('span');
      position.setAttribute('aria-live', 'polite');
      let page = 0;
      const previous = button(t('compPrevious'), () => renderPage(page - 1));
      const next = button(t('compNext'), () => renderPage(page + 1));
      pager.append(previous, position, next);
      function renderPage(index) {
        page = index;
        const start = page * COMPRESSION_PAGE_SIZE;
        const rows = operations.slice(start, start + COMPRESSION_PAGE_SIZE).map((entry) => {
          const finished = new Date(entry.finished_ms);
          const timestamp = node('time', '', finishedDate.format(finished));
          timestamp.dateTime = finished.toISOString();
          const id = entry.agent_id || entry.run_id || entry.session_id;
          const location = node('span', 'identity', compressionLocation(entry));
          if (id) location.append(Object.assign(node('small', 'muted', id.slice(0, 8)), { title: id }));
          const hasAfter = Number.isFinite(entry.after_tokens);
          const savings = hasAfter && entry.before_tokens > 0 ? 1 - entry.after_tokens / entry.before_tokens : null;
          const unchanged = entry.outcome === 'ok' && hasAfter && entry.after_tokens >= entry.before_tokens;
          return [timestamp, location, t(entry.mode === 'manual' ? 'compManual' : 'compAutomatic'),
            unchanged ? t('compUnchanged') : compressionOutcome(entry.outcome), num(entry.threshold_tokens, true),
            num(entry.before_tokens, true), num(entry.after_tokens, true), rate(savings), compressionCalls(entry.calls)];
        });
        const details = table(t('compressions'), ['compFinished', 'compLocation', 'compMode', 'compStatus', 'compThreshold',
          'compBefore', 'compAfter', 'compReduced', 'compModels'], rows);
        details.classList.add('compression-table');
        list.replaceChildren(details);
        previous.disabled = page === 0;
        next.disabled = page + 1 === pageCount;
        position.textContent = t('compPage', { page: num(page + 1, true), pages: num(pageCount, true) });
      }
      renderPage(0);
      section.append(list);
      if (pageCount > 1) section.append(pager);
    }
    if (unlinked.length) {
      const rows = unlinked.map((row) => [compressionLocation(row), groupName(row), num(row.calls, true),
        executionCoverage(num(row.input_tokens, true), row.input_samples, row.calls),
        executionCoverage(num(row.output_tokens, true), row.output_samples, row.calls),
        executionCoverage(num(row.total_tokens, true), row.total_samples, row.calls)]);
      section.append(node('h3', 'execution-subheading', t('compLegacy')), notice(t('compLegacyHelp')),
        node('div', 'panel', table(t('compLegacy'), ['compLocation', 'model', 'calls', 'input', 'output', 'tokens'], rows)));
    }
    return section;
  }

  const compressions = (response) => [compressionSection(response)];

  function skillTable(rows) {
    return table(t('skills'), ['skill', 'executions'], rows.map((row) => [
      row.name || t('skillUnknown'), amount(row.executions),
    ]));
  }

  function shareImage(date, source, totals) {
    const lines = [
      [t('tokens'), num(totals.tokens)], [t('sessions'), num(totals.sessions)],
      [t('calls'), num(totals.calls)], [t('cost'), cost(totals)],
    ];
    const canvas = node('canvas');
    const width = 720;
    const margin = 40;
    const rowHeight = 48;
    canvas.width = width;
    canvas.height = 152 + rowHeight * lines.length;
    const ctx = canvas.getContext('2d');
    if (!ctx) throw new Error('Unable to create canvas context');
    ctx.fillStyle = '#ffffff';
    ctx.fillRect(0, 0, width, canvas.height);
    ctx.fillStyle = '#182432';
    ctx.font = 'bold 32px system-ui';
    ctx.fillText(t('title'), margin, 58);
    ctx.font = '20px system-ui';
    ctx.fillText(`${fullDate(date)}　${t(source)}`, margin, 95);
    lines.forEach(([label, value], index) => {
      const y = 147 + index * rowHeight;
      ctx.strokeStyle = '#d6dbe2';
      ctx.beginPath();
      ctx.moveTo(margin, y - 29);
      ctx.lineTo(width - margin, y - 29);
      ctx.stroke();
      ctx.textAlign = 'left';
      ctx.fillText(label, margin, y);
      ctx.textAlign = 'right';
      ctx.fillText(value, width - margin, y);
    });
    return canvas.toDataURL('image/png');
  }

  function day(response, range) {
    const totals = response.totals;
    const section = region(fullDate(range.start));
    const sharePanel = node('div', 'image-panel');
    const share = button(t('share'), () => {
      try {
        const url = shareImage(range.start, state.source, totals);
        const image = node('img');
        image.src = url;
        image.alt = dayReadout(range.start, totals);
        const download = node('a', 'download', t('download'));
        download.href = url;
        download.download = `token-stats-${range.start}.png`;
        const close = button(t('close'), () => { sharePanel.replaceChildren(); share.focus(); });
        sharePanel.replaceChildren(image, notice(t('imageHelp')), download, close);
        download.focus();
      } catch (error) {
        console.warn('token-stats: PNG encoding failed', { name: error?.name });
        sharePanel.replaceChildren(notice(t('imageError')));
      }
    });
    share.disabled = !totals.calls;
    section.firstElementChild.append(share);
    const pricing = totals.unpriced_calls > 0
      ? totals.priced_calls > 0
        ? t('unpricedCoverage', { priced: num(totals.priced_calls), unpriced: num(totals.unpriced_calls) })
        : t('unpricedCount', { count: num(totals.unpriced_calls) })
      : null;
    section.append(metrics(metric('tokens', amount(totals.tokens)), metric('sessions', amount(totals.sessions)),
      metric('calls', amount(totals.calls)), metric('cost', cost(totals), pricing)), sharePanel);
    const parts = [section];
    const columns = ['model', 'input', 'output', 'cache_read', 'cache_rate', 'prefillSpeed', 'decodeSpeed', 'calls', 'cost'];
    if (response.models.length) {
      const rows = [...response.models].sort((a, b) => (b.totals.tokens ?? -1) - (a.totals.tokens ?? -1))
        .map((row) => [groupName(row), amount(row.totals.input), amount(row.totals.output), amount(row.totals.cache_read),
          rate(row.totals.cache_rate), inferenceSpeed(row.totals, 'prefill'), inferenceSpeed(row.totals, 'decode'),
          amount(row.totals.calls), cost(row.totals)]);
      const modelTable = table(t('modelDetails'), columns, rows);
      modelTable.classList.add('model-speeds');
      parts.push(region(t('modelDetails'), node('div', 'panel', modelTable), notice(t('cacheHelp')), notice(t('speedHelp'))));
    }
    if (response.compressions) parts.push(compressionSection(response));
    parts.push(executionSection(response));
    const skillRows = [...response.skills].sort((a, b) => b.executions - a.executions);
    const skillsSection = region(t('skills'), notice(t('skillHelp')));
    skillsSection.append(skillRows.length
      ? node('div', 'panel', skillTable(skillRows))
      : node('div', 'panel', notice(t('noSkills'))));
    parts.push(skillsSection);
    return parts;
  }

  const renderers = { overview, calendar, day, agents, compressions };
  const views = ['overview', 'calendar', 'agents', 'compressions'];

  function renderResult(response, range) {
    const notices = [];
    if (response.skipped_rows > 0) notices.push(notice(t('skipped', { count: num(response.skipped_rows) })));
    const totals = response.totals;
    const showsTotalUsage = state.view !== 'agents' && state.view !== 'compressions';
    if (showsTotalUsage && !totals.calls && !response.executions?.runs.length && !response.compressions?.operations.length) notices.push(notice(emptyText()));
    else if (showsTotalUsage && totals.known_usage_calls < totals.calls) {
      notices.push(notice(t('coverage', { known: num(totals.known_usage_calls), calls: num(totals.calls) })));
    }
    content.replaceChildren(...notices, ...renderers[state.view](response, range));
  }

  function renderChrome(range) {
    for (const control of byId('navigation').children) {
      if (control.dataset.view === (state.view === 'day' ? 'calendar' : state.view)) control.setAttribute('aria-current', 'page');
      else control.removeAttribute('aria-current');
    }
    const rangeLabel = state.view === 'day' ? fullDate(range.start) : state.view === 'calendar' ? monthDate(range.start)
      : t('range', range.window ? { start: finishedDate.format(range.window.start_ms), end: finishedDate.format(range.window.end_ms) }
        : { start: fullDate(range.start), end: fullDate(range.end) });
    byId('range').textContent = rangeLabel;
    byId('agent-range-filter').hidden = state.view !== 'agents' && state.view !== 'compressions';
    byId('agent-range-select').value = state.agentRange;
    byId('source-filter').hidden = state.view === 'overview';
    byId('source-select').value = state.source;
    byId('back').hidden = state.view !== 'day';
  }

  function focusTarget(target) {
    if (!target) return;
    let element = target === 'heading' ? content.querySelector('h2') : byId(target);
    if (target === 'date') element = content.querySelector(`[data-date='${state.date}']`);
    if (!element || element.disabled) element = content.querySelector('h2, .message button');
    element?.focus();
  }

  async function load({ focus, refresh = false } = {}) {
    const now = Date.now();
    currentDay = today(now);
    const range = requestRange(state.view, currentDay, state.month, state.date, state.agentRange, now);
    const view = state.view;
    const source = state.source;
    const sequence = ++state.sequence;
    renderChrome(range);
    if (state.result?.view !== view) content.replaceChildren();
    content.setAttribute('aria-busy', 'true');
    content.inert = true;
    status.textContent = t('loading');
    try {
      const response = await query(range, source);
      if (sequence !== state.sequence) return;
      state.result = { view };
      renderResult(response, range);
      status.textContent = refresh ? t('refreshed') : '';
    } catch (error) {
      if (sequence !== state.sequence) return;
      state.result = null;
      const kind = error?.kind || 'error';
      console.warn('token-stats: query failed', { kind, detail: range.detail });
      const message = node('section', 'panel message', node('p', '', t(kind)), button(t('retry'), () => load({ refresh: true })));
      content.replaceChildren(message);
      status.textContent = t(kind);
    } finally {
      if (sequence === state.sequence) {
        content.setAttribute('aria-busy', 'false');
        content.inert = false;
        focusTarget(focus);
      }
    }
  }

  function go(view, focus = 'heading') {
    if (state.view === view) return;
    state.view = view;
    load({ focus });
  }

  document.title = t('title');
  byId('header').append(node('h1', '', t('title')));
  const nav = byId('navigation');
  nav.setAttribute('aria-label', t('nav'));
  for (const view of views) {
    const control = button(t(view), () => go(view));
    control.dataset.view = view;
    nav.append(control);
  }
  const back = button(t('back'), () => go('calendar', 'date'));
  back.id = 'back';
  const select = node('select');
  for (const source of SOURCES) {
    const option = node('option', '', t(source));
    option.value = source;
    select.append(option);
  }
  select.addEventListener('change', () => { state.source = select.value; load(); });
  const range = node('span', 'range');
  range.id = 'range';
  select.id = 'source-select';
  const sourceFilter = node('label', '', t('source'), select);
  sourceFilter.id = 'source-filter';
  const rangeSelect = node('select');
  rangeSelect.id = 'agent-range-select';
  for (const key of Object.keys(AGENT_PERIODS)) {
    const option = node('option', '', t(key));
    option.value = key;
    rangeSelect.append(option);
  }
  rangeSelect.addEventListener('change', () => { state.agentRange = rangeSelect.value; load(); });
  const rangeFilter = node('label', '', t('agentRange'), rangeSelect);
  rangeFilter.id = 'agent-range-filter';
  byId('filters').append(back, range, rangeFilter, sourceFilter, button(t('refresh'), () => load({ refresh: true })));
  load();
})();
