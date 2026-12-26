#!/usr/bin/env ruby
# frozen_string_literal: true

# willdeep-config 的页面契约：全局默认模型、常用 token 档位、以及解析器已经接受的键。
# 只读写临时目录里的配置，不碰 ~/.willdeep。

Encoding.default_external = Encoding::UTF_8

require "tmpdir"
require "fileutils"
require "json"

ROOT = File.expand_path("../..", __dir__)
LIB = File.join(ROOT, "crates/willdeep-cli/assets/willdeep-config/server")
$LOAD_PATH.unshift(File.join(LIB, "lib"))
require File.join(LIB, "config_server.rb")

failures = []

def check(failures, label)
  yield
rescue StandardError => e
  failures << "#{label}: #{e.class}: #{e.message}"
end

def assert_equal(expected, actual, label)
  return if expected == actual
  raise "#{label}: expected #{expected.inspect}, got #{actual.inspect}"
end

SAMPLE = <<~TOML
  version = 1
  default_provider = "magpie"

  [providers.magpie]
  provider = "openai-compatible"
  model = "glm-5"
  context_window = 131072
  max_output_tokens = 32768

  [providers.local]
  provider = "openai-compatible"
  model = "qwen"

  [subagents.implementer]
  max_turns = 24
  context_window = 65536
TOML

Dir.mktmpdir("willdeep-config-test") do |dir|
  path = File.join(dir, "config.toml")
  File.write(path, SAMPLE)
  box = WilldeepConfig::Toolbox.new(config_path: path, backup_dir: File.join(dir, "backups"))
  args = { "path" => path }

  check(failures, "recognized keys") do
    snapshot = box.call("config.snapshot", args)
    unknown = snapshot["unknownKeys"].map { |entry| [entry["section"], entry["key"]] }
    assert_equal([], unknown, "unknownKeys")
    provider = snapshot["sections"].find { |section| section["name"] == "providers.magpie" }
    keys = provider["fields"].map { |field| field["key"] }
    %w[context_window max_output_tokens vision_model].each do |key|
      raise "providers missing #{key}" unless keys.include?(key)
    end
    subagent = snapshot["sections"].find { |section| section["name"] == "subagents.implementer" }
    sub_keys = subagent["fields"].map { |field| field["key"] }
    %w[max_turns model token_budget].each do |key|
      raise "subagents missing #{key}" unless sub_keys.include?(key)
    end
    expected_presets = [
      ["32K", 32_768], ["64K", 65_536], ["96K", 98_304], ["128K", 131_072],
      ["192K", 196_608], ["256K", 262_144], ["384K", 393_216], ["1M", 1_048_576]
    ]
    agent = snapshot["sections"].find { |section| section["name"] == "agent" }
    [
      ["providers.magpie.context_window", provider["fields"].find { |field| field["key"] == "context_window" }],
      ["providers.magpie.max_output_tokens", provider["fields"].find { |field| field["key"] == "max_output_tokens" }],
      ["agent.compressor_context_window", agent["fields"].find { |field| field["key"] == "compressor_context_window" }]
    ].each do |label, field|
      presets = field["presets"].map { |preset| [preset[:label], preset[:value]] }
      assert_equal(expected_presets, presets, "#{label} presets")
    end
  end

  check(failures, "attachment shortcut round-trips without stealing reserved keys") do
    file = File.join(dir, "shortcut.toml")
    File.write(file, SAMPLE + "\n[ui]\nmode = \"compact\"\n")
    read_field = lambda do
      sections = box.call("config.snapshot", "path" => file).fetch("sections")
      ui = sections.find { |section| section["name"] == "ui" }
      ui.fetch("fields").find { |field| field["key"] == "attachment_shortcut" }
    end
    field = read_field.call
    assert_equal("default", field.fetch("source"), "shortcut source")
    assert_equal("Ctrl+K", field.fetch("value"), "default shortcut")
    assert_equal(%w[Ctrl+K Alt+K F3], field.fetch("options"), "shortcut choices")
    save = lambda do |value|
      box.call("config.apply", "path" => file, "confirm" => true,
               "edits" => [{ "op" => "set", "section" => "ui", "key" => "attachment_shortcut", "value" => value }])
    end
    %w[Alt+K F3 Ctrl+K].each do |value|
      raise "shortcut refused" unless save.call(value)["ok"]
      assert_equal(value, read_field.call.fetch("value"), "saved shortcut")
      raise "changed UI mode" unless File.read(file).include?('mode = "compact"')
    end
    before = File.read(file)
    %w[Ctrl+Q Ctrl+X k].each do |value|
      raise "reserved key accepted" if save.call(value)["ok"]
      assert_equal(before, File.read(file), "rejected key must not change file")
    end
  end

  check(failures, "default model projection") do
    snapshot = box.call("config.snapshot", args)
    root = snapshot["sections"].find { |section| section["name"] == "" }
    model = root["fields"].find { |field| field["key"] == "default_model" }
    assert_equal("glm-5", model["value"], "projected model")
    assert_equal("magpie", model["provider"], "projected provider")
    assert_equal(true, model["virtual"], "virtual")
  end

  check(failures, "saving the default model writes the provider") do
    result = box.call("config.apply", args.merge(
      "confirm" => true,
      "edits" => [
        { "op" => "set", "section" => "", "key" => "default_provider", "value" => "local" },
        { "op" => "set", "section" => "", "key" => "default_model", "value" => "qwen-next" }
      ]
    ))
    raise "apply failed: #{result['message']}" unless result["ok"]
    text = File.read(path)
    raise "default provider not switched" unless text.include?('default_provider = "local"')
    raise "model written to the wrong provider" if text.match?(/^model = "qwen-next"/) && text.split("[providers.local]").last.split(/^\[/).first !~ /qwen-next/
    local = text.split("[providers.local]", 2).last.split(/^\[/, 2).first
    magpie = text.split("[providers.magpie]", 2).last.split(/^\[/, 2).first
    raise "local model not updated: #{local}" unless local.include?('model = "qwen-next"')
    raise "magpie model changed unexpectedly" if magpie.include?("qwen-next")
  end

  check(failures, "preset value round-trips") do
    result = box.call("config.apply", args.merge(
      "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "providers.magpie", "key" => "max_output_tokens", "value" => 1_048_576 }]
    ))
    raise "apply failed: #{result['message']}" unless result["ok"]
    raise "1M not stored" unless File.read(path).include?("max_output_tokens = 1048576")
  end

  check(failures, "a default model edit follows the provider already in the file") do
    fresh = File.join(dir, "follow.toml")
    File.write(fresh, SAMPLE)
    result = box.call("config.apply", {
      "path" => fresh, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "", "key" => "default_model", "value" => "glm-next" }]
    })
    raise "apply failed: #{result['message']}" unless result["ok"]
    text = File.read(fresh)
    raise "default provider was changed: #{text}" unless text.include?('default_provider = "magpie"')
    magpie = text.split("[providers.magpie]", 2).last.split(/^\[/, 2).first
    local = text.split("[providers.local]", 2).last.split(/^\[/, 2).first
    raise "model not written to the current default provider:\n#{magpie}" unless magpie.include?('model = "glm-next"')
    raise "the other provider changed:\n#{local}" if local.include?("glm-next")
  end

  # 页面存得下、运行时才拒绝，是 128 回合那次故障的成因：schema 的区间必须在
  # 写入前拦住，而不是只写在字段说明里。
  check(failures, "an integer outside its declared range is refused before writing") do
    ranged = File.join(dir, "ranged.toml")
    File.write(ranged, SAMPLE)
    before = File.read(ranged)
    result = box.call("config.apply", {
      "path" => ranged, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "subagents.implementer", "key" => "max_turns", "value" => 1001 }]
    })
    raise "1001 turns was accepted: #{result}" if result["ok"]
    reasons = (result.dig("details", "edits") || []).map { |edit| edit["reason"].to_s }.join(" ")
    raise "the refusal does not name the range: #{result}" unless reasons.include?("1000")
    raise "a refused edit was written" unless File.read(ranged) == before

    accepted = box.call("config.apply", {
      "path" => ranged, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "subagents.implementer", "key" => "max_turns", "value" => 128 }]
    })
    raise "128 turns was refused: #{accepted['message']}" unless accepted["ok"]
    raise "128 turns was not stored" unless File.read(ranged).include?("max_turns = 128")
  end

  check(failures, "a default model without any provider is refused") do
    bare = File.join(dir, "bare.toml")
    File.write(bare, "version = 1\n")
    result = box.call("config.apply", {
      "path" => bare, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "", "key" => "default_model", "value" => "x" }]
    })
    raise "a model with no provider was accepted" if result["ok"]
    raise "the empty file was modified" unless File.read(bare) == "version = 1\n"
  end

  check(failures, "skill library") do
    home = File.join(dir, "home")
    ENV["WD_HOME"] = home
    created = box.call("skills.create", { "name" => "demo", "content" => "---\nname: Demo\ndescription: 示例\n---\n\nhello\n" })
    raise "create failed: #{created['message']}" unless created["ok"]
    listed = box.call("skills.library", {})
    skill = listed["skills"].find { |item| item["identifier"] == "demo" }
    raise "created skill not listed: #{listed.inspect}" unless skill
    assert_equal(true, skill["editable"], "user skill editable")
    read = box.call("skills.read", { "directory" => skill["directory"] })
    raise "read failed: #{read['message']}" unless read["content"].include?("hello")
    wrote = box.call("skills.write", { "directory" => skill["directory"], "content" => "rewritten\n" })
    raise "write failed: #{wrote['message']}" unless wrote["ok"]
    bad_name = box.call("skills.create", { "name" => "../escape", "content" => "x" })
    raise "a name with .. was accepted" if bad_name["ok"]
    shared = File.join(home, ".agents", "skills", "shared")
    FileUtils.mkdir_p(shared)
    File.write(File.join(shared, "SKILL.md"), "---\nname: Shared\n---\n\n")
    again = box.call("skills.library", {})
    foreign = again["skills"].find { |item| item["identifier"] == "shared" }
    assert_equal(false, foreign["editable"], "shared skill stays read-only")
    blocked = box.call("skills.write", { "directory" => foreign["directory"], "content" => "nope" })
    raise "a shared skill was modified" if blocked["ok"]
    unconfirmed = box.call("skills.remove", { "directory" => skill["directory"] })
    raise "remove without confirm was accepted" if unconfirmed["ok"]
    removed = box.call("skills.remove", { "directory" => skill["directory"], "confirm" => true })
    raise "remove failed: #{removed['message']}" unless removed["ok"]
    raise "skill directory survived" if File.exist?(skill["directory"])
  ensure
    ENV.delete("WD_HOME")
  end

  check(failures, "rule library") do
    home = File.join(dir, "rule-home")
    ENV["WD_HOME"] = home
    restored = box.call("rules.restore", {})
    raise "restore failed: #{restored['message']}" unless restored["ok"]
    raise "bundled rules not written" unless File.file?(restored["path"])
    again = box.call("rules.restore", {})
    raise "restore overwrote an existing file" if again["ok"]
    enabled = box.call("config.apply", args.merge(
      "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "rules", "key" => "files", "value" => [restored["path"]] }]
    ))
    raise "enabling the rule failed: #{enabled['message']}" unless enabled["ok"]
    listed = box.call("rules.library", {})
    entry = listed["entries"].find { |item| item["name"] == "agentrules.md" }
    assert_equal(true, entry["enabled"], "enabled flag follows [rules].files")
    read = box.call("rules.read", { "path" => restored["path"] })
    raise "read failed" unless read["content"].include?("MUST")
    outside = box.call("rules.read", { "path" => "/etc/hosts" })
    raise "a rule outside the rules directory was read" if outside["ok"]
    traversal = box.call("rules.read", { "path" => File.join(home, "rules", "..", "config.toml") })
    raise ".. in a rule path was accepted" if traversal["ok"]
  ensure
    ENV.delete("WD_HOME")
  end

  check(failures, "the config version only accepts the value the runtime knows") do
    target = File.join(dir, "version.toml")
    File.write(target, "version = 1\n")
    snapshot = box.call("config.snapshot", { "path" => target })
    version = snapshot["sections"].find { |item| item["name"] == "" }["fields"].find { |field| field["key"] == "version" }
    assert_equal([1], version["options"], "version options")
    %w[2 0 -1 999].each do |value|
      result = box.call("config.apply", {
        "path" => target, "confirm" => true,
        "edits" => [{ "op" => "set", "section" => "", "key" => "version", "value" => value.to_i }]
      })
      raise "version = #{value} was accepted" if result["ok"]
    end
    raise "a refused edit was written" unless File.read(target) == "version = 1\n"
    accepted = box.call("config.apply", {
      "path" => target, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "", "key" => "version", "value" => 1 }]
    })
    raise "version = 1 was refused: #{accepted['message']}" unless accepted["ok"]
  end

  check(failures, "web is a known editable section") do
    with_web = File.join(dir, "web.toml")
    File.write(with_web, SAMPLE + "\n[web]\nlisten = \"127.0.0.1:9900\"\n")
    snapshot = box.call("config.snapshot", { "path" => with_web })
    assert_equal([], snapshot["unknownKeys"], "web is not unknown")
    section = snapshot["sections"].find { |item| item["name"] == "web" }
    raise "no web section" unless section
    assert_equal("static", section["kind"], "web kind")
    assert_equal(true, section["editable"], "web editable")
    assert_equal(%w[listen], section["fields"].map { |field| field["key"] }, "web fields")
    listen = section["fields"].find { |field| field["key"] == "listen" }
    assert_equal("127.0.0.1:9900", listen["value"], "listen value")

    absent = box.call("config.snapshot", args)
    default_card = absent["sections"].find { |item| item["name"] == "web" }
    default_listen = default_card["fields"].find { |field| field["key"] == "listen" }
    assert_equal("127.0.0.1:9847", default_listen["value"], "listen default")
  end

  check(failures, "web listen is validated before writing") do
    target = File.join(dir, "web-format.toml")
    File.write(target, SAMPLE)
    before = File.read(target)
    [
      ["listen", "localhost:9847"],
      ["listen", "127.0.0.1"]
    ].each do |key, value|
      result = box.call("config.apply", {
        "path" => target, "confirm" => true,
        "edits" => [{ "op" => "set", "section" => "web", "key" => key, "value" => value }]
      })
      raise "#{key}=#{value.inspect} was accepted" if result["ok"]
    end
    raise "a refused edit was written" unless File.read(target) == before

    result = box.call("config.apply", {
      "path" => target, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "web", "key" => "listen", "value" => "127.0.0.1:9900" }]
    })
    raise "listen=127.0.0.1:9900 was refused: #{result['message']}" unless result["ok"]
  end

  check(failures, "intake is a known editable section") do
    with_intake = File.join(dir, "intake.toml")
    File.write(with_intake, SAMPLE + "\n[intake]\nenabled = true\nlisten = \"127.0.0.1:9857\"\n")
    snapshot = box.call("config.snapshot", { "path" => with_intake })
    assert_equal([], snapshot["unknownKeys"], "intake is not unknown")
    section = snapshot["sections"].find { |item| item["name"] == "intake" }
    raise "no intake section" unless section
    assert_equal("static", section["kind"], "intake kind")
    assert_equal(true, section["editable"], "intake editable")
    assert_equal(%w[enabled listen public_url cloudflare_tunnel cloudflare_tunnel_token], section["fields"].map { |field| field["key"] }, "intake fields")
    tunnel = section["fields"].find { |field| field["key"] == "cloudflare_tunnel" }
    assert_equal(false, tunnel["value"], "Cloudflare Tunnel default")
    token = section["fields"].find { |field| field["key"] == "cloudflare_tunnel_token" }
    assert_equal(true, token["secret"], "Cloudflare Tunnel credential is masked")
    listen = section["fields"].find { |field| field["key"] == "listen" }
    assert_equal("127.0.0.1:9857", listen["value"], "listen value")

    absent = box.call("config.snapshot", args)
    default_card = absent["sections"].find { |item| item["name"] == "intake" }
    enabled = default_card["fields"].find { |field| field["key"] == "enabled" }
    assert_equal(false, enabled["value"], "enabled default")
  end

  check(failures, "intake listen and public_url are validated before writing") do
    target = File.join(dir, "intake-format.toml")
    File.write(target, SAMPLE)
    before = File.read(target)
    [
      ["listen", "localhost:9857"],
      ["listen", "127.0.0.1"],
      ["public_url", "example.com"],
      ["public_url", "https://example.com/intake"],
      ["public_url", "https://user@example.com"]
    ].each do |key, value|
      result = box.call("config.apply", {
        "path" => target, "confirm" => true,
        "edits" => [{ "op" => "set", "section" => "intake", "key" => key, "value" => value }]
      })
      raise "#{key}=#{value.inspect} was accepted" if result["ok"]
    end
    raise "a refused edit was written" unless File.read(target) == before

    [["listen", "0.0.0.0:9857"], ["listen", "[::1]:9857"], ["public_url", ""],
     ["public_url", "https://例子.测试"], ["public_url", "https://intake.example.com/"]].each do |key, value|
      result = box.call("config.apply", {
        "path" => target, "confirm" => true,
        "edits" => [{ "op" => "set", "section" => "intake", "key" => key, "value" => value }]
      })
      raise "#{key}=#{value.inspect} was refused: #{result['message']}" unless result["ok"]
    end
  end

  check(failures, "federation keeps intake enabled with a public URL") do
    target = File.join(dir, "intake-federation.toml")
    File.write(target, SAMPLE + "\n[federation]\nenabled = true\nworkspace = \"/tmp\"\n" \
                                "\n[intake]\nenabled = true\npublic_url = \"https://intake.example.com\"\n")
    before = File.read(target)
    disabled = box.call("config.apply", {
      "path" => target, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "intake", "key" => "enabled", "value" => false }]
    })
    raise "disabling intake under federation was accepted" if disabled["ok"]
    raise "the refused edit was written" unless File.read(target) == before

    cleared = box.call("config.apply", {
      "path" => target, "confirm" => true,
      "edits" => [{ "op" => "unset", "section" => "intake", "key" => "public_url" }]
    })
    raise "clearing public_url under federation was accepted" if cleared["ok"]

    unrelated = box.call("config.apply", {
      "path" => target, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "notifications", "key" => "sound", "value" => "off" }]
    })
    raise "an unrelated edit was refused: #{unrelated['message']}" unless unrelated["ok"]
  end

  check(failures, "intake array tables stay read-only") do
    target = File.join(dir, "intake-sites.toml")
    File.write(target, SAMPLE + "\n[intake]\nenabled = true\n\n[[intake.sites]]\nslug = \"docs\"\nroot = \"/srv/docs\"\n")
    snapshot = box.call("config.snapshot", { "path" => target })
    sites = snapshot["sections"].find { |item| item["name"] == "intake.sites" }
    raise "intake.sites should stay visible" unless sites
    assert_equal("unknown", sites["kind"], "intake.sites kind")
    assert_equal(false, sites["editable"], "intake.sites editable")

    applied = box.call("config.apply", {
      "path" => target, "confirm" => true,
      "edits" => [{ "op" => "set", "section" => "intake", "key" => "public_url", "value" => "https://intake.example.com" }]
    })
    raise "apply failed: #{applied['message']}" unless applied["ok"]
    text = File.read(target)
    raise "sites were dropped" unless text.include?("[[intake.sites]]") && text.include?('slug = "docs"')
  end

  check(failures, "provider models_uri appends /v1 only for root paths and preserves custom prefixes") do
    cases = {
      "https://api.openai.com" => "https://api.openai.com/v1/models",
      "https://api.openai.com/" => "https://api.openai.com/v1/models",
      "https://api.openai.com/v1" => "https://api.openai.com/v1/models",
      "https://api.openai.com/v1/" => "https://api.openai.com/v1/models",
      "https://example.invalid/v3/" => "https://example.invalid/v3/models",
      "https://ark.cn-beijing.volces.com/api/v3" => "https://ark.cn-beijing.volces.com/api/v3/models",
      "https://ark.cn-beijing.volces.com/api/v3/" => "https://ark.cn-beijing.volces.com/api/v3/models",
      "https://open.bigmodel.cn/api/paas/v4" => "https://open.bigmodel.cn/api/paas/v4/models",
      "https://example.invalid/v3/models" => "https://example.invalid/v3/models"
    }
    cases.each do |input, expected|
      actual = WilldeepConfig::ProviderModels.models_uri(input).to_s
      assert_equal(expected, actual, "models_uri(#{input})")
    end
  end
end

if failures.empty?
  puts "config plugin checks passed"
  exit 0
end

warn "#{failures.length} config plugin check(s) failed:"
failures.each { |failure| warn "  - #{failure}" }
exit 1
