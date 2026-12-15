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
  raise "permissions are not opt-in" unless fields.call(global).values_at("codex", "agy") == %w[ask ask]
  raise "legacy binding lost" unless fields.call(role)["external_executor"] == "antigravity"

  switch = set.call(role, "external_executor", "codex")
  before = File.read(path)
  [switch, set.call("subagents.ops_runner", "external_executor", "agy"),
   set.call(global, "agy", "always"), set.call(global, "codex_model", "--invalid"),
   set.call(global, "agy_model", "a\nb"), set.call(global, "agy_model", "a" * 257)].each do |edit|
    raise "accepted invalid edit #{edit}" if apply.call([edit])["ok"] || File.read(path) != before
  end
  result = apply.call([switch, { "op" => "unset", "section" => role, "key" => "external_effort" },
                       set.call(global, "codex", "auto"), set.call(global, "agy", "off"),
                       set.call(global, "codex_model", "private/coder")])
  raise result.inspect unless result["ok"]
  raise "role changed unexpectedly" unless fields.call(role).values_at("external_executor", "models") == ["codex", ["private"]]
  raise "settings did not persist" unless fields.call(global).values_at("codex", "agy", "codex_model") == %w[auto off private/coder]
  raise "failed to clear role binding" unless apply.call([{ "op" => "unset", "section" => role, "key" => "external_executor" }])["ok"]
  raise "unexpected native binding" unless fields.call(role)["external_executor"].nil?
end

puts "external agent settings passed"
