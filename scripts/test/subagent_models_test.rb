#!/usr/bin/env ruby
# frozen_string_literal: true

require "json"
require "tmpdir"
server = File.expand_path("../../crates/willdeep-cli/assets/willdeep-config/server", __dir__)
$LOAD_PATH.unshift(File.join(server, "lib"))
require File.join(server, "config_server")

results = []
check = lambda do |name, &block|
  block.call
  results << { name: name, passed: true }
rescue StandardError => error
  results << { name: name, passed: false, error: error.message }
end
assert = ->(condition, message) { raise message unless condition }

Dir.mktmpdir("subagent-models-") do |dir|
  path = File.join(dir, "config.toml")
  File.write(path, "version=1\n[subagents.generalist]\nmodel='legacy-private'\n")
  toolbox = WilldeepConfig::Toolbox.new(config_path: path, backup_dir: File.join(dir, "backups"))
  apply = lambda do |edits|
    toolbox.call("config.apply", { "path" => path, "confirm" => true, "edits" => edits })
  end
  set = ->(key, value) { { "op" => "set", "section" => "subagents.generalist", "key" => key, "value" => value } }
  check.call("ordered pool and random mode round trip") do
    result = apply.call([set.call("models", ["private-b", "private-a"]), set.call("model_selection", "random"),
                         { "op" => "unset", "section" => "subagents.generalist", "key" => "model" }])
    assert.call(result["ok"], result.inspect)
    snapshot = toolbox.call("config.snapshot", { "path" => path })
    fields = snapshot.fetch("sections").find { |s| s["name"] == "subagents.generalist" }.fetch("fields")
    assert.call(fields.find { |f| f["key"] == "models" }["value"] == ["private-b", "private-a"], "order lost")
    assert.call(fields.find { |f| f["key"] == "model_selection" }["value"] == "random", "mode lost")
    assert.call(!fields.find { |f| f["key"] == "model" }["hasValue"], "obsolete scalar survived")
  end
  [["duplicate", ["a", "a"]], ["blank", [""]], ["whitespace", [" a"]], ["unicode whitespace", [" a"]], ["control", ["a\nb"]],
   ["oversized", ["x" * 257]], ["non-string false", [false]], ["non-array", "a"]].each do |name, models|
    check.call("reject #{name} without writing") do
      before = File.read(path)
      result = apply.call([set.call("models", models)])
      assert.call(!result["ok"], "invalid models accepted: #{name}")
      assert.call(File.read(path) == before, "invalid models changed configuration")
    end
  end
  check.call("unknown selection mode is rejected") do
    assert.call(!apply.call([set.call("model_selection", "shuffle")])["ok"], "unknown mode accepted")
  end
  check.call("empty pool and round robin are valid") do
    assert.call(apply.call([set.call("models", []), set.call("model_selection", "round_robin")])["ok"], "empty pool rejected")
  end
end

puts JSON.generate({ passed: results.count { |r| r[:passed] }, failed: results.count { |r| !r[:passed] }, checks: results })
puts "\n| Check | Result |\n| --- | --- |"
results.each { |r| puts "| #{r[:name]} | #{r[:passed] ? 'PASS' : "FAIL: #{r[:error]}"} |" }
exit(results.all? { |r| r[:passed] } ? 0 : 1)
