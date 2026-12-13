# frozen_string_literal: true

# Read-only counts from the local Runtime. Never emit raw labels, prompts,
# arguments, IDs, workspace names, free-form errors or unrecognised enum values.
require "date"
require "json"
require "optparse"

module HarnessMetrics
  module_function

  STATUSES = %w[queued running waiting completed partial failed cancelled interrupted blocked].freeze
  DECISIONS = %w[allow_once always_allow deny].freeze

  def day(value)
    date = Date.iso8601(value)
    Time.new(date.year, date.month, date.day, 0, 0, 0, "+08:00").to_i
  end

  def duration(row, from, to)
    start = row[from]
    finish = row[to]
    finish - start if start.is_a?(Integer) && finish.is_a?(Integer) && finish >= start && start.positive?
  end

  def latency(samples)
    sorted = samples.compact.sort
    quantile = ->(p) { sorted[(p * sorted.length).ceil - 1] unless sorted.empty? }
    { n: sorted.length, p50_s: quantile.call(0.5), p95_s: quantile.call(0.95) }
  end

  def sample(rows)
    by_status = rows.map { |row| STATUSES.include?(row["status"]) ? row["status"] : "other" }.tally
    {
      count: rows.length, status: by_status,
      completed_pct: rows.empty? ? nil : (100.0 * by_status.fetch("completed", 0) / rows.length).round(1),
      elapsed: latency(rows.map { |row| duration(row, "created_at", "completed_at") })
    }
  end

  def report(data, start_at: nil, end_at: nil)
    tasks = data.fetch("tasks").select do |row|
      t = row["created_at"]
      row["id"] && t.is_a?(Integer) && (!start_at || t >= start_at) && (!end_at || t < end_at)
    end.uniq { |row| row["id"] }
    ids = tasks.to_h { |row| [row["id"], true] }
    gates = data.fetch("interactions").select { |row| row["id"] && ids.key?(row["task_id"]) }.uniq { |row| row["id"] }
    approvals = gates.select { |row| row.dig("kind", "type") == "approval" }
    resolved = approvals.select { |row| row["status"] == "resolved" }
    groups = approvals.group_by { |row| row["task_id"] }
    children = data.fetch("agents").select { |row| row["parent_id"] && ids.key?(row["task_id"]) }
    preflights = children.select { |row| row["label"].to_s.start_with?("runtime preflight:") }
    delegated_ids = children.to_h { |row| [row["task_id"], true] }
    auto_ids = preflights.to_h { |row| [row["task_id"], true] }
    delegated, direct = tasks.partition { |row| delegated_ids.key?(row["id"]) }
    {
      tasks: sample(tasks),
      human: {
        approvals: approvals.length, tasks_with_approval: groups.size,
        per_100_tasks: tasks.empty? ? nil : (100.0 * approvals.length / tasks.length).round(1),
        tasks_with_repeated_approvals: groups.count { |_, group| group.length > 1 },
        questions: gates.count { |row| row.dig("kind", "type") == "question" },
        decisions: resolved.map { |row| row.dig("resolution", "type") }.select { |d| DECISIONS.include?(d) }.tally,
        wait: latency(resolved.map { |row| duration(row, "created_at", "resolved_at") })
      },
      with_worker: sample(delegated), without_recorded_worker: sample(direct),
      with_preflight: sample(delegated.select { |row| auto_ids.key?(row["id"]) }),
      workers: sample(children), preflights: sample(preflights),
      verifier: children.map { |row| row["verifier_passed"] }.select { |v| v == true || v == false }.tally
    }
  end

  def run(args)
    home = ENV.fetch("WILLDEEP_HOME") { File.expand_path("~/.willdeep") }
    from = to = split = nil
    OptionParser.new do |opts|
      opts.banner = "Usage: ruby scripts/harness_metrics.rb [options] (Shanghai dates, inclusive)"
      opts.on("--home DIR") { |v| home = v }
      opts.on("--since YYYY-MM-DD") { |v| from = day(v) }
      opts.on("--until YYYY-MM-DD") { |v| to = day(v) + 86_400 }
      opts.on("--split YYYY-MM-DD", "First date of second sample") { |v| split = day(v) }
    end.parse!(args)
    raise ArgumentError if !args.empty? || (from && to && from >= to) ||
                           (split && ((from && split <= from) || (to && split >= to)))
    data = %w[tasks interactions agents].to_h do |name|
      rows = JSON.parse(File.read(File.join(home, "runtime", "#{name}.json")))
      raise ArgumentError unless rows.is_a?(Array) && rows.all? { |row| row.is_a?(Hash) }
      [name, rows]
    end
    output = if split
               { earlier: report(data, start_at: from, end_at: split), later: report(data, start_at: split, end_at: to) }
             else
               report(data, start_at: from, end_at: to)
             end
    puts JSON.pretty_generate(output)
  end
end

if $PROGRAM_NAME == __FILE__
  begin
    HarnessMetrics.run(ARGV)
  rescue SystemCallError, ArgumentError, OptionParser::ParseError, JSON::ParserError, TypeError
    abort "Cannot read local Runtime samples or invalid date range. Check --home and --help."
  end
end
