#!/usr/bin/env ruby
# frozen_string_literal: true

require 'optparse'
require 'yaml'
require_relative 'ci_verify_plan'

module LocalVerify
  ROOT = File.expand_path('..', __dir__)
  DEFAULT_GROUPS = %w[static web-plugins eval-scripts release-packaging macos-test].freeze
  LOCAL_GROUPS = %w[static web-plugins eval-scripts release-packaging macos-test].freeze

  Step = Struct.new(:name, :group, :command, :chdir, keyword_init: true)

  class Error < StandardError; end

  module_function

  def parse_groups(raw, default:)
    text = raw.to_s.strip
    return default.dup if text.empty?

    tokens = text.split(/[,\s]+/).map { |item| item.strip.downcase }.reject(&:empty?)
    unknown = tokens.reject { |token| LOCAL_GROUPS.include?(token) }.uniq
    unless unknown.empty?
      raise Error, "unknown local group(s): #{unknown.join(', ')} (valid: #{LOCAL_GROUPS.join(', ')})"
    end

    tokens.uniq
  end

  def steps_for(groups:, version: nil, full_rust_tests: false, skip_rust_tests: [], build_web: nil)
    selected = groups.uniq
    steps = []
    needs_web_build = if build_web.nil?
                        (selected.include?('static') || selected.include?('web-plugins') || selected.include?('macos-test')) &&
                          !File.directory?(File.join(ROOT, 'web', 'dist'))
                      else
                        build_web
                      end

    if needs_web_build
      steps << Step.new(
        name: 'Build embedded Web frontend (web/dist prerequisite)',
        group: 'web-plugins',
        command: %w[yarn build],
        chdir: File.join(ROOT, 'web')
      )
    end

    if selected.include?('static')
      steps << Step.new(name: 'Rust format check', group: 'static', command: %w[cargo fmt --all -- --check], chdir: ROOT)
      steps << Step.new(name: 'Hand-maintained file size boundary', group: 'static', command: %w[ruby scripts/check_source_size.rb], chdir: ROOT)
      steps << Step.new(name: 'Rust clippy (-D warnings)', group: 'static', command: %w[cargo clippy --workspace --all-targets -- -D warnings], chdir: ROOT)
      steps << Step.new(name: 'Web lint', group: 'static', command: %w[yarn lint], chdir: File.join(ROOT, 'web'))
      steps << Step.new(name: 'CI sample shell syntax', group: 'static', command: %w[bash -n examples/ci/run-task.sh], chdir: ROOT)
      steps << Step.new(
        name: 'CI sample YAML parse',
        group: 'static',
        command: [
          'ruby', '-ryaml', '-e',
          'ARGV.each { |p| YAML.safe_load_file(p, aliases: true) }',
          'examples/ci/github-actions.yml',
          'examples/ci/gitlab-ci.yml'
        ],
        chdir: ROOT
      )
    end

    if selected.include?('web-plugins')
      steps << Step.new(name: 'Configuration Web bridge regression', group: 'web-plugins', command: %w[node --test scripts/test/config_web_bridge_test.mjs], chdir: ROOT)
      steps << Step.new(name: 'Magpie Agent plugin contract', group: 'web-plugins', command: %w[yarn test], chdir: File.join(ROOT, 'integrations', 'magpie'))
    end

    if selected.include?('eval-scripts')
      steps << Step.new(name: 'CI runner fallback offline contract', group: 'eval-scripts', command: %w[ruby scripts/test/ci_self_hosted_attempt_test.rb --report-dir target/ci-runner-contracts], chdir: ROOT)
      steps << Step.new(name: 'CI verify plan & local verify tests', group: 'eval-scripts', command: %w[ruby scripts/test/ci_verify_plan_test.rb], chdir: ROOT)
      steps << Step.new(name: 'Model eval self-check', group: 'eval-scripts', command: %w[ruby scripts/test/model_eval_test.rb], chdir: ROOT)
      steps << Step.new(name: 'P0 eval tasks contract', group: 'eval-scripts', command: %w[ruby scripts/test/p0_eval_tasks_test.rb --report-dir target/p0-eval-contracts], chdir: ROOT)
      steps << Step.new(name: 'Agent reliability regression tests', group: 'eval-scripts', command: %w[ruby scripts/test/agent_reliability_regression_test.rb], chdir: ROOT)
      steps << Step.new(name: 'Browser runtime support tests', group: 'eval-scripts', command: %w[ruby scripts/test/support/browser_runtime_support_test.rb], chdir: ROOT)
      steps << Step.new(name: 'Agent reliability manifest check', group: 'eval-scripts', command: %w[ruby scripts/agent_reliability_regression.rb --check-manifest], chdir: ROOT)
      steps << Step.new(name: 'Model eval tasks check', group: 'eval-scripts', command: %w[ruby scripts/model_eval.rb --check-tasks], chdir: ROOT)
      steps << Step.new(name: 'Agent metrics self-check', group: 'eval-scripts', command: %w[ruby scripts/test/agent_metrics_test.rb], chdir: ROOT)
      steps << Step.new(name: 'Prompt RSI gate self-check', group: 'eval-scripts', command: %w[ruby scripts/test/prompt_rsi_test.rb], chdir: ROOT)
      steps << Step.new(name: 'Eval execution tests', group: 'eval-scripts', command: %w[ruby scripts/test/eval_execution_test.rb], chdir: ROOT)
      steps << Step.new(name: 'Feedback health tests', group: 'eval-scripts', command: %w[ruby scripts/test/feedback_health_test.rb], chdir: ROOT)
    end

    if selected.include?('release-packaging')
      if version && !version.strip.empty?
        steps << Step.new(name: "Release version metadata (#{version})", group: 'release-packaging', command: ['ruby', 'scripts/check_release_version.rb', version.strip], chdir: ROOT)
      end
      steps << Step.new(name: 'npm package contract tests', group: 'release-packaging', command: %w[ruby scripts/test/npm_willdeep_test.rb], chdir: ROOT)
      steps << Step.new(name: 'npm publish script tests', group: 'release-packaging', command: %w[ruby scripts/test/publish_npm_willdeep_test.rb], chdir: ROOT)
    end

    if selected.include?('macos-test')
      cargo_args = CiVerifyPlan.cargo_test_argv(
        locked: false,
        lib_only: !full_rust_tests,
        skip_rust_tests: skip_rust_tests
      )
      label = full_rust_tests ? 'Local macOS cargo test (full workspace)' : 'Local macOS cargo test (--lib fast unit suite)'
      steps << Step.new(name: label, group: 'macos-test', command: ['cargo', *cargo_args], chdir: ROOT)
    end

    steps
  end

  def recommended_ci_skip_groups(passed_groups)
    CiVerifyPlan::LOCAL_SKIPPABLE_RECOMMENDATION_ORDER.select { |group| passed_groups.include?(group) }
  end

  def print_catalog
    puts 'Verification Categories (Local vs. GitHub Remote):'
    puts ''
    CiVerifyPlan::GROUP_DEFINITIONS.each do |group, meta|
      puts format('  %-16s [%s]  %s', group, meta[:owner].upcase.ljust(6), meta[:summary])
    end
    puts ''
    puts "Local default groups: #{DEFAULT_GROUPS.join(', ')}"
    puts "Remote default skip on plain tag push: #{CiVerifyPlan::DEFAULT_RELEASE_SKIP_GROUPS.join(', ')}"
  end

  def main(argv)
    options = {
      groups: nil,
      skip_groups: nil,
      version: nil,
      full_rust_tests: false,
      skip_rust_tests: [],
      build_web: nil,
      dry_run: false,
      list: false
    }

    OptionParser.new do |parser|
      parser.banner = 'Usage: ruby scripts/local_verify.rb [options]'
      parser.on('--list', 'List all verification categories and exit') { options[:list] = true }
      parser.on('--groups CSV', "Groups to run (default: #{DEFAULT_GROUPS.join(',')})") { |v| options[:groups] = v }
      parser.on('--skip-groups CSV', 'Local groups to skip') { |v| options[:skip_groups] = v }
      parser.on('--version VER', 'Release version to validate with check_release_version.rb (e.g. 0.192.0)') { |v| options[:version] = v }
      parser.on('--full-rust-tests', 'Run full cargo test --workspace locally instead of fast --lib unit suite') { options[:full_rust_tests] = true }
      parser.on('--skip-rust-tests CSV', 'Comma-separated Rust test filters passed to cargo test -- --skip') { |v| options[:skip_rust_tests] = CiVerifyPlan.parse_skip_rust_tests(v) }
      parser.on('--build-web', 'Force rebuilding web/dist before running checks') { options[:build_web] = true }
      parser.on('--no-build-web', 'Do not rebuild web/dist even if missing') { options[:build_web] = false }
      parser.on('--dry-run', 'Print planned commands without executing') { options[:dry_run] = true }
    end.parse!(argv)

    if options[:list]
      print_catalog
      return
    end

    groups = parse_groups(options[:groups], default: DEFAULT_GROUPS)
    skipped = parse_groups(options[:skip_groups], default: [])
    groups -= skipped
    raise Error, 'no local verification groups selected' if groups.empty?

    steps = steps_for(
      groups: groups,
      version: options[:version],
      full_rust_tests: options[:full_rust_tests],
      skip_rust_tests: options[:skip_rust_tests],
      build_web: options[:build_web]
    )

    puts "Local verification groups: #{groups.join(', ')}"
    puts "Total steps: #{steps.length}"
    puts ''

    started_all = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    steps.each_with_index do |step, idx|
      rel_dir = step.chdir == ROOT ? '.' : step.chdir.delete_prefix("#{ROOT}/")
      cmd_str = step.command.join(' ')
      puts "[#{idx + 1}/#{steps.length}] (#{step.group}) #{step.name}"
      puts "    cwd=#{rel_dir} $ #{cmd_str}"
      next if options[:dry_run]

      t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      ok = Dir.chdir(step.chdir) { system(*step.command) }
      elapsed = format('%.1fs', Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0)
      unless ok
        warn "FAILED [#{step.group}] #{step.name} after #{elapsed}"
        exit 1
      end
      puts "    OK (#{elapsed})"
    end

    total_elapsed = format('%.1fs', Process.clock_gettime(Process::CLOCK_MONOTONIC) - started_all)
    puts ''
    puts options[:dry_run] ? 'Dry run complete.' : "All local verification checks passed in #{total_elapsed}."

    recommended = recommended_ci_skip_groups(groups)
    tag_placeholder = options[:version] ? "v#{options[:version].delete_prefix('v')}" : 'vX.Y.Z'
    puts ''
    puts 'GitHub Remote release will still verify: linux-rust, aarch64, wsl-smoke, SDK dry-run, npm pack, and 4-platform builds.'
    unless recommended.empty?
      puts 'Recommended annotated release tag (skips categories already verified locally):'
      puts "  git tag -a #{tag_placeholder} -m \"Release #{tag_placeholder}\" -m \"ci-skip: #{recommended.join(',')}\""
      puts "  git push origin #{tag_placeholder}"
    end
  rescue Error, CiVerifyPlan::Error, OptionParser::ParseError => error
    warn "local_verify error: #{error.message}"
    exit 1
  end
end

LocalVerify.main(ARGV.dup) if $PROGRAM_NAME == __FILE__
