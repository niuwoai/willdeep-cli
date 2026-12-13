# frozen_string_literal: true

require "minitest/autorun"
require_relative "harness_metrics"

class HarnessMetricsTest < Minitest::Test
  def test_unique_gates_cohort_bounds_and_privacy
    midnight = HarnessMetrics.day("2026-12-12")
    gate = { "task_id" => "id", "id" => "g", "kind" => { "type" => "approval" }, "status" => "resolved",
             "resolution" => { "type" => "deny" }, "created_at" => midnight, "resolved_at" => midnight + 5 }
    task = { "id" => "id", "created_at" => midnight, "completed_at" => midnight + 8, "status" => "completed" }
    child = { "task_id" => "id", "label" => "runtime preflight: secret", "parent_id" => "root", "status" => "secret" }
    data = { "tasks" => [task, task.merge("id" => "old", "created_at" => midnight - 1)],
             "interactions" => [gate, gate, gate.merge("id" => "2", "task_id" => "old")],
             "agents" => [child, child.merge("parent_id" => nil)] }
    report = HarnessMetrics.report(data, start_at: midnight)
    assert_equal 1, report.dig(:tasks, :count)
    assert_equal 1, report.dig(:human, :decisions, "deny")
    assert_equal 5, report.dig(:human, :wait, :p95_s)
    assert_equal 100.0, report.dig(:human, :per_100_tasks)
    assert_equal 8, report.dig(:with_preflight, :elapsed, :p50_s)
    assert_equal 1, report.dig(:workers, :count)
    refute_includes JSON.generate(report), "secret"
    assert_nil HarnessMetrics.report(data, end_at: midnight - 1).dig(:tasks, :completed_pct)
    assert_nil HarnessMetrics.duration({ "a" => 10, "b" => 9 }, "a", "b")
    assert_equal 19, HarnessMetrics.latency((1..20).to_a)[:p95_s]
  end
end
