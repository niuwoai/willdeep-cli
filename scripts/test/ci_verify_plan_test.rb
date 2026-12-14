#!/usr/bin/env ruby
# frozen_string_literal: true

require 'minitest/autorun'
require 'open3'
require 'tmpdir'
require_relative '../ci_verify_plan'
require_relative '../local_verify'

class CiVerifyPlanTest < Minitest::Test
  def test_parse_skip_groups_defaults_none_and_validation
    assert_equal %w[macos-test], CiVerifyPlan.parse_skip_groups('', default: %w[macos-test])
    assert_equal [], CiVerifyPlan.parse_skip_groups('none', default: %w[macos-test])
    assert_equal %w[static macos-test eval-scripts],
                 CiVerifyPlan.parse_skip_groups('STATIC, macos-test  eval-scripts, static')

    assert_raises(CiVerifyPlan::Error) do
      CiVerifyPlan.parse_skip_groups('none,static')
    end
    assert_raises(CiVerifyPlan::Error) do
      CiVerifyPlan.parse_skip_groups('static,not-a-group')
    end
  end

  def test_parse_skip_rust_tests_sanitizes_filters
    assert_equal [], CiVerifyPlan.parse_skip_rust_tests('')
    assert_equal %w[flaky_one daemon::restart_test test-2.0],
                 CiVerifyPlan.parse_skip_rust_tests('flaky_one, daemon::restart_test test-2.0 flaky_one')

    ['foo;rm -rf /', '$(whoami)', 'a b|c', 'foo/bar'].each do |bad|
      assert_raises(CiVerifyPlan::Error, bad) do
        CiVerifyPlan.parse_skip_rust_tests(bad)
      end
    end
  end

  def test_cargo_test_argv_builds_expected_arguments
    assert_equal %w[test --workspace], CiVerifyPlan.cargo_test_argv
    assert_equal %w[test --locked --workspace --lib -- --skip one --skip two::three],
                 CiVerifyPlan.cargo_test_argv(locked: true, lib_only: true, skip_rust_tests: 'one,two::three')
  end

  def test_resolve_lightweight_vs_annotated_tags_in_real_git_repo
    Dir.mktmpdir do |dir|
      run_git!(dir, 'init', '-q')
      run_git!(dir, 'config', 'user.name', 'Test User')
      run_git!(dir, 'config', 'user.email', 'test@example.com')
      File.write(File.join(dir, 'README.md'), "hello\n")
      run_git!(dir, 'add', 'README.md')
      # Put a ci-skip line inside the commit message to prove lightweight tags ignore it.
      run_git!(dir, 'commit', '-q', '-m', "Normal commit\n\nci-skip: linux-rust")

      # 1. Lightweight tag: ignores commit message, applies default release skip (macos-test).
      run_git!(dir, 'tag', 'v0.192.0')
      light_plan = CiVerifyPlan.resolve(event_name: 'push', tag: 'v0.192.0', chdir: dir)
      assert_equal '0.192.0', light_plan.version
      refute light_plan.is_rc
      assert_equal %w[macos-test], light_plan.skip_groups
      assert_equal 'default', light_plan.source

      # 2. Annotated tag with explicit ci-skip and ci-skip-tests.
      run_git!(dir, 'tag', '-a', 'v0.192.1-rc1',
               '-m', 'Release v0.192.1-rc1',
               '-m', 'ci-skip: static,macos-test,eval-scripts,web-plugins',
               '-m', 'ci-skip-tests: slow_one,suite::flaky')
      ann_plan = CiVerifyPlan.resolve(event_name: 'push', tag: 'v0.192.1-rc1', chdir: dir)
      assert_equal '0.192.1-rc1', ann_plan.version
      assert ann_plan.is_rc
      assert_equal %w[static macos-test eval-scripts web-plugins], ann_plan.skip_groups
      assert_equal %w[slow_one suite::flaky], ann_plan.skip_rust_tests
      assert_equal 'tag-annotation', ann_plan.source

      # 3. Annotated tag with ci-skip: none forces full suite including macos-test.
      run_git!(dir, 'tag', '-a', 'v0.192.2', '-m', 'Full verify', '-m', 'ci-skip: none')
      full_plan = CiVerifyPlan.resolve(event_name: 'push', tag: 'v0.192.2', chdir: dir)
      assert_equal [], full_plan.skip_groups
      assert_equal 'tag-annotation', full_plan.source

      # 4. workflow_dispatch uses dispatch inputs directly.
      dispatch_plan = CiVerifyPlan.resolve(
        event_name: 'workflow_dispatch',
        tag: 'v0.192.0',
        dispatch_skip_groups: 'static,macos-test,linux-rust-e2e',
        dispatch_skip_rust_tests: 'test_a',
        chdir: dir
      )
      assert_equal %w[static macos-test linux-rust-e2e], dispatch_plan.skip_groups
      assert_equal %w[test_a], dispatch_plan.skip_rust_tests
      assert_equal 'workflow_dispatch', dispatch_plan.source
    end
  end

  def test_local_verify_steps_and_recommendation
    steps = LocalVerify.steps_for(
      groups: %w[static web-plugins eval-scripts release-packaging macos-test],
      version: '0.192.0',
      full_rust_tests: false,
      skip_rust_tests: %w[flaky_one],
      build_web: false
    )
    assert steps.any? { |s| s.group == 'static' && s.command == %w[cargo clippy --workspace --all-targets -- -D warnings] }
    assert steps.any? { |s| s.group == 'release-packaging' && s.command == %w[ruby scripts/check_release_version.rb 0.192.0] }
    assert steps.any? { |s| s.group == 'macos-test' && s.command == %w[cargo test --workspace --lib -- --skip flaky_one] }

    assert_equal %w[static macos-test eval-scripts web-plugins],
                 LocalVerify.recommended_ci_skip_groups(%w[static web-plugins eval-scripts release-packaging macos-test])
    assert_equal %w[static],
                 LocalVerify.recommended_ci_skip_groups(%w[static release-packaging])
  end

  def test_local_verify_cli_list_and_dry_run
    out, err, status = Open3.capture3('ruby', File.expand_path('../local_verify.rb', __dir__), '--list')
    assert status.success?, err
    assert_includes out, 'static'
    assert_includes out, 'macos-test'
    assert_includes out, 'eval-scripts'

    out, err, status = Open3.capture3(
      'ruby', File.expand_path('../local_verify.rb', __dir__),
      '--groups', 'static,macos-test', '--version', '0.192.0', '--no-build-web', '--dry-run'
    )
    assert status.success?, err
    assert_includes out, 'ci-skip: static,macos-test'
    assert_includes out, 'git tag -a v0.192.0'
  end

  private

  def run_git!(dir, *args)
    out, err, status = Open3.capture3('git', *args, chdir: dir)
    raise "git #{args.join(' ')} failed: #{out}#{err}" unless status.success?
  end
end
