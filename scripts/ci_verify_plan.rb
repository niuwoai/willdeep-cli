#!/usr/bin/env ruby
# frozen_string_literal: true

require 'optparse'
require 'open3'

module CiVerifyPlan
  GROUP_DEFINITIONS = {
    'static' => {
      owner: 'local',
      summary: 'cargo fmt, clippy, source-size limit, web yarn lint, CI sample YAML/Shell syntax'
    },
    'macos-test' => {
      owner: 'local',
      summary: 'macOS cargo test suite (skipped by default on release tags; macOS universal build still runs)'
    },
    'eval-scripts' => {
      owner: 'local',
      summary: 'Ruby eval, metrics, RSI, and CI-runner offline contract self-checks'
    },
    'web-plugins' => {
      owner: 'local',
      summary: 'Web config bridge test and Magpie Agent plugin contract tests'
    },
    'linux-rust-e2e' => {
      owner: 'remote',
      summary: 'Linux x86_64 Rust integration/e2e tests (skipping this still runs cargo test --workspace --lib)'
    },
    'linux-rust' => {
      owner: 'remote',
      summary: 'All Linux x86_64 cargo test suites (emergency skip only)'
    },
    'aarch64' => {
      owner: 'remote',
      summary: 'Linux aarch64-unknown-linux-gnu cargo test job'
    },
    'wsl-smoke' => {
      owner: 'remote',
      summary: 'Linux x86_64 release binary & ELF ABI smoke test'
    }
  }.freeze

  SKIPPABLE_GROUPS = GROUP_DEFINITIONS.keys.freeze
  DEFAULT_RELEASE_SKIP_GROUPS = %w[macos-test].freeze
  LOCAL_SKIPPABLE_RECOMMENDATION_ORDER = %w[static macos-test eval-scripts web-plugins].freeze

  TAG_RE = /\Av\d+\.\d+\.\d+(?:[-+][A-Za-z0-9.-]+)?\z/
  SAFE_RUST_TEST_FILTER_RE = /\A[A-Za-z0-9_:\-\.]+\z/

  class Error < StandardError; end

  Plan = Struct.new(:tag, :version, :is_rc, :skip_groups, :skip_rust_tests, :source, keyword_init: true) do
    def skip_groups_csv
      skip_groups.join(',')
    end

    def skip_rust_tests_csv
      skip_rust_tests.join(',')
    end

    def github_outputs
      {
        'tag' => tag,
        'version' => version,
        'is_rc' => is_rc ? 'true' : 'false',
        'skip_groups' => skip_groups_csv,
        'skip_rust_tests' => skip_rust_tests_csv
      }
    end
  end

  module_function

  def parse_skip_groups(raw, default: [])
    text = raw.to_s.strip
    return default.dup if text.empty?

    tokens = text.split(/[,\s]+/).map { |item| item.strip.downcase }.reject(&:empty?)
    return [] if tokens == ['none']

    if tokens.include?('none')
      raise Error, 'ci-skip cannot combine "none" with other groups'
    end

    unknown = tokens.reject { |token| SKIPPABLE_GROUPS.include?(token) }.uniq
    unless unknown.empty?
      raise Error, "unknown ci-skip group(s): #{unknown.join(', ')} (valid: #{(SKIPPABLE_GROUPS + ['none']).join(', ')})"
    end

    tokens.uniq
  end

  def parse_skip_rust_tests(raw)
    text = raw.to_s.strip
    return [] if text.empty?

    tokens = text.split(/[,\s]+/).map(&:strip).reject(&:empty?)
    invalid = tokens.reject { |token| SAFE_RUST_TEST_FILTER_RE.match?(token) }.uniq
    unless invalid.empty?
      raise Error, "invalid Rust test skip filter(s): #{invalid.join(', ')} (allowed chars: A-Za-z0-9_:-.)"
    end

    tokens.uniq
  end

  def extract_annotation_directives(annotation)
    directives = {}
    annotation.to_s.each_line do |line|
      next unless (match = line.strip.match(/\A(ci-skip|ci-skip-tests)\s*:\s*(.*)\z/i))

      directives[match[1].downcase] = match[2].strip
    end
    directives
  end

  def read_annotated_tag_message(tag, chdir: Dir.pwd)
    ref = "refs/tags/#{tag}"
    type_out, _err, type_status = Open3.capture3('git', 'cat-file', '-t', ref, chdir: chdir)
    return nil unless type_status.success? && type_out.strip == 'tag'

    msg_out, _err, msg_status = Open3.capture3('git', 'for-each-ref', '--format=%(contents)', ref, chdir: chdir)
    return nil unless msg_status.success?

    msg_out
  end

  def resolve(event_name:, tag:, dispatch_skip_groups: nil, dispatch_skip_rust_tests: nil,
              tag_annotation: :auto, chdir: Dir.pwd)
    clean_tag = tag.to_s.strip
    raise Error, "invalid release tag #{clean_tag.inspect} (expected vX.Y.Z)" unless TAG_RE.match?(clean_tag)

    version = clean_tag.delete_prefix('v')
    is_rc = clean_tag.include?('-rc')

    if event_name.to_s == 'workflow_dispatch'
      skip_groups = parse_skip_groups(dispatch_skip_groups, default: DEFAULT_RELEASE_SKIP_GROUPS)
      skip_rust_tests = parse_skip_rust_tests(dispatch_skip_rust_tests)
      source = 'workflow_dispatch'
    else
      annotation = tag_annotation == :auto ? read_annotated_tag_message(clean_tag, chdir: chdir) : tag_annotation
      directives = extract_annotation_directives(annotation)
      if directives.key?('ci-skip')
        skip_groups = parse_skip_groups(directives['ci-skip'], default: [])
        source = 'tag-annotation'
      else
        skip_groups = DEFAULT_RELEASE_SKIP_GROUPS.dup
        source = 'default'
      end
      skip_rust_tests = parse_skip_rust_tests(directives['ci-skip-tests'])
    end

    Plan.new(
      tag: clean_tag,
      version: version,
      is_rc: is_rc,
      skip_groups: skip_groups,
      skip_rust_tests: skip_rust_tests,
      source: source
    )
  end

  def cargo_test_argv(locked: false, lib_only: false, skip_rust_tests: [])
    filters = skip_rust_tests.is_a?(Array) ? parse_skip_rust_tests(skip_rust_tests.join(',')) : parse_skip_rust_tests(skip_rust_tests)
    argv = ['test']
    argv << '--locked' if locked
    argv << '--workspace'
    argv << '--lib' if lib_only
    unless filters.empty?
      argv << '--'
      filters.each do |filter|
        argv << '--skip'
        argv << filter
      end
    end
    argv
  end

  def write_github_outputs(path, outputs)
    File.open(path, 'a') do |file|
      outputs.each do |key, value|
        raise Error, "output #{key} cannot contain newlines" if value.to_s.include?("\n")

        file.puts("#{key}=#{value}")
      end
    end
  end

  def main(argv)
    subcommand = argv.shift
    case subcommand
    when 'release-plan'
      options = {
        event_name: ENV.fetch('GITHUB_EVENT_NAME', 'push'),
        tag: ENV.fetch('RELEASE_TAG', ''),
        dispatch_skip_groups: ENV['DISPATCH_SKIP_GROUPS'],
        dispatch_skip_rust_tests: ENV['DISPATCH_SKIP_RUST_TESTS'],
        github_output: ENV['GITHUB_OUTPUT']
      }
      OptionParser.new do |parser|
        parser.on('--event NAME') { |v| options[:event_name] = v }
        parser.on('--tag TAG') { |v| options[:tag] = v }
        parser.on('--skip-groups CSV') { |v| options[:dispatch_skip_groups] = v }
        parser.on('--skip-rust-tests CSV') { |v| options[:dispatch_skip_rust_tests] = v }
        parser.on('--github-output PATH') { |v| options[:github_output] = v }
      end.parse!(argv)

      plan = resolve(
        event_name: options[:event_name],
        tag: options[:tag],
        dispatch_skip_groups: options[:dispatch_skip_groups],
        dispatch_skip_rust_tests: options[:dispatch_skip_rust_tests]
      )
      write_github_outputs(options[:github_output], plan.github_outputs) if options[:github_output] && !options[:github_output].empty?
      puts "Release verification plan (#{plan.source}):"
      puts "  tag: #{plan.tag} (version=#{plan.version}, is_rc=#{plan.is_rc})"
      puts "  skip_groups: #{plan.skip_groups.empty? ? '(none — full suite)' : plan.skip_groups_csv}"
      puts "  skip_rust_tests: #{plan.skip_rust_tests.empty? ? '(none)' : plan.skip_rust_tests_csv}"
    when 'cargo-test'
      options = { locked: false, lib_only: false, skip_rust_tests: '', print_args_only: false }
      OptionParser.new do |parser|
        parser.on('--locked') { options[:locked] = true }
        parser.on('--lib-only') { options[:lib_only] = true }
        parser.on('--skip-rust-tests CSV') { |v| options[:skip_rust_tests] = v }
        parser.on('--print-args-only') { options[:print_args_only] = true }
      end.parse!(argv)

      cargo_args = cargo_test_argv(
        locked: options[:locked],
        lib_only: options[:lib_only],
        skip_rust_tests: options[:skip_rust_tests]
      )
      if options[:print_args_only]
        # Exclude leading "test" for actions-rust-cross args input.
        puts cargo_args.drop(1).join(' ')
      else
        puts "Running: cargo #{cargo_args.join(' ')}"
        exec('cargo', *cargo_args)
      end
    else
      warn 'Usage: ruby scripts/ci_verify_plan.rb <release-plan|cargo-test> [options]'
      exit 2
    end
  rescue Error, OptionParser::ParseError => error
    warn "ci_verify_plan error: #{error.message}"
    exit 1
  end
end

CiVerifyPlan.main(ARGV.dup) if $PROGRAM_NAME == __FILE__
