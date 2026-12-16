#!/usr/bin/env ruby
# frozen_string_literal: true

require "tmpdir"
require_relative "../../crates/willdeep-cli/assets/willdeep-config/server/config_server"

Dir.mktmpdir("willdeep-external-agents-") do |dir|
  path = File.join(dir, "config.toml")
  role = "subagents.reviewer"
  global = "external_agents"
  File.write(path, "version=1\n[#{role}]\nexternal_executor='antigravity'\nexternal_effort='high'\nmodels=['private']\n")
  tool = WilldeepConfig::Toolbox.new(config_path: path, backup_dir: File.join(dir, "backups"))
  fields = lambda do |section|
    snapshot = tool.call("config.snapshot", { "path" => path })
    snapshot.fetch("sections").find { |item| item["name"] == section }.fetch("fields").to_h { |field| [field["key"], field["value"]] }
  end
  set = ->(section, key, value) { { "op" => "set", "section" => section, "key" => key, "value" => value } }
  apply = ->(edits) { tool.call("config.apply", { "path" => path, "confirm" => true, "edits" => edits }) }
  raise "permissions are not opt-in" unless fields.call(global).values_at("claude", "codex", "agy") == %w[ask ask ask]
  raise "legacy binding lost" unless fields.call(role)["external_executor"] == "antigravity"

  switch = set.call(role, "external_executor", "codex")
  before = File.read(path)
  [switch, set.call("subagents.ops_runner", "external_executor", "agy"),
   set.call("subagents.ops_runner", "external_executor", "claude"),
   set.call(global, "agy", "always"), set.call(global, "claude_model", "--invalid"),
   set.call(global, "codex_model", "--invalid"),
   set.call(global, "agy_model", "a\nb"), set.call(global, "agy_model", "a" * 257)].each do |edit|
    raise "accepted invalid edit #{edit}" if apply.call([edit])["ok"] || File.read(path) != before
  end
  result = apply.call([switch, { "op" => "unset", "section" => role, "key" => "external_effort" },
                       set.call(global, "claude", "auto"),
                       set.call(global, "codex", "auto"), set.call(global, "agy", "off"),
                       set.call(global, "claude_model", "sonnet"),
                       set.call(global, "codex_model", "private/coder")])
  raise result.inspect unless result["ok"]
  raise "role changed unexpectedly" unless fields.call(role).values_at("external_executor", "models") == ["codex", ["private"]]
  raise "settings did not persist" unless fields.call(global).values_at("claude", "codex", "agy", "claude_model", "codex_model") == %w[auto auto off sonnet private/coder]
  raise "failed to switch to claude" unless apply.call([set.call(role, "external_executor", "claude")])["ok"]
  raise "claude binding lost" unless fields.call(role)["external_executor"] == "claude"
  raise "failed to clear role binding" unless apply.call([{ "op" => "unset", "section" => role, "key" => "external_executor" }])["ok"]
  raise "unexpected native binding" unless fields.call(role)["external_executor"].nil?
  # Reject adding an unknown subagent profile name like [subagents.agy], while allowing removal of an existing misplaced one.
  bad_role = apply.call([set.call("subagents.agy", "max_turns", 10)])
  raise "accepted unknown subagent role [subagents.agy]" if bad_role["ok"]
  File.write(path, File.read(path) + "\n[subagents.agy]\nmax_turns = 10\n")
  removed = apply.call([{ "op" => "removeSection", "section" => "subagents.agy" }])
  raise "failed to remove misplaced [subagents.agy]: #{removed.inspect}" unless removed["ok"]
end

puts "external agent settings passed"
