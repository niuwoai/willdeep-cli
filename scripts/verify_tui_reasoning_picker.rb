#!/usr/bin/env ruby
# frozen_string_literal: true
# Real PTY + private Runtime for the reasoning-effort picker.
# Usage: ruby scripts/verify_tui_reasoning_picker.rb BINARY NEW_OUTPUT_DIRECTORY
require 'tmpdir'
require_relative 'test/support/tui_tool_visuals_support'

module ReasoningPickerAcceptance
  A = ToolVisualAcceptance
  module_function

  def chat(screen) = A.chat(screen)

  def marker_row(screen)
    rows = screen.fetch('lines')
    rows.each_index.find { |index| rows[index].include?('○') || rows[index].include?('●') }
  end

  def selected_label(screen, labels)
    # The selected label is bright (fg 11) in the label row.
    row = screen.fetch('lines').each_with_index.find do |line, _|
      labels.any? { |label| line.include?(label) } && !line.include?('Current')
    end
    A.assert(row, 'level labels are not visible')
    text, y = row
    labels.find { |label| text.include?(label) }
  end

  def run(binary, output)
    raise 'output directory must be new or empty' if File.exist?(output) && (!File.directory?(output) || !Dir.empty?(output))
    FileUtils.mkdir_p(output, mode: 0o700)
    root = Dir.mktmpdir('wd-reasoning-picker-')
    env = A.environment(root)
    workspace = File.join(root, 'workspace')
    FileUtils.mkdir_p(workspace, mode: 0o700)
    provider = ToolVisualProvider.new
    config, session = A.configure(env, workspace, 'full', provider)
    started = false
    tui = nil
    result = {passed: false, checks: [], cleanup_errors: []}
    begin
      interaction_command(env, binary, '--config', config, 'daemon', 'start')
      started = true
      A.api(env, binary, config, 'workspace.register', root: workspace, name: 'Private reasoning picker acceptance', access: 'full_access')
      A.api(env, binary, config, 'workspace.set_approval_mode', root: workspace, approval_mode: 'full_access', confirm_full_access: true)
      tui = ToolVisualPty.new(binary, env, config, workspace, session)
      tui.wait('resumed private session') { |screen| chat(screen).include?('TOOL_VISUALS_READY') }

      tui.paste('/effort')
      tui.write("\r")
      tui.wait('reasoning picker opens') { |screen| screen.fetch('lines').any? { |line| line.include?('Reasoning effort') } }
      A.assert(marker_row(tui.screen), 'picker has no track markers')
      A.assert(chat(tui.screen).include?('Provider default'), 'default level is not labelled')
      tui.snapshot(File.join(output), '01-picker-open')
      result[:checks] << 'bare /effort opens the picker with a level track'

      tui.write("\e[C")
      tui.write("\e[C")
      tui.wait('second level selected') { |screen| screen.fetch('lines').any? { |line| line.include?('Balanced speed') } }
      A.assert(chat(tui.screen).include?('Current: Provider default'), 'current level changed before applying')
      tui.snapshot(File.join(output), '02-medium-selected')
      result[:checks] << 'right arrow moves the slider and updates the description'

      tui.write("\r")
      tui.wait('choice applied') { |screen| chat(screen).include?('Reasoning level switched: medium') }
      A.assert(!tui.screen.fetch('lines').any? { |line| line.include?('Reasoning effort') }, 'picker stayed open after apply')
      tui.snapshot(File.join(output), '03-applied')
      result[:checks] << 'Enter applies the level and closes the picker'

      tui.paste('/effort')
      tui.write("\r")
      tui.wait('picker reopens on the current level') { |screen| screen.fetch('lines').any? { |line| line.include?('Current: medium') } }
      tui.write("\e")
      tui.wait('Esc closes the picker') { |screen| screen.fetch('lines').none? { |line| line.include?('Reasoning effort') } }
      result[:checks] << 'reopening shows the applied level; Esc cancels without changing it'

      tui.paste('/effort')
      tui.write("\r")
      tui.wait('picker opens again') { |screen| screen.fetch('lines').any? { |line| line.include?('Reasoning effort') } }
      tui.write("\e[D")
      tui.write("\e[D")
      tui.write("\r")
      tui.wait('default restored') { |screen| chat(screen).include?('Restored the Provider') }
      result[:checks] << 'the first entry restores the Provider default'
      provider.assert_healthy!
      result[:passed] = true
    rescue StandardError, Interrupt => error
      result[:error] = "#{error.class}: #{error.message}"
    ensure
      actions = [
        ['capture last frame', -> { tui&.snapshot(File.join(output), 'last-frame') if tui&.screen }],
        ['close PTY', -> { tui&.close }],
        ['stop private Runtime', -> { interaction_command(env, binary, '--config', config, 'daemon', 'stop') if started }],
        ['close Provider', -> { provider.close }]
      ]
      actions.each do |name, action|
        action.call
      rescue StandardError => error
        result[:cleanup_errors] << "#{name}: #{error.class}: #{error.message}"
      end
      result[:passed] &&= result[:cleanup_errors].empty?
    end
    File.write(File.join(output, 'report.json'), JSON.pretty_generate(result))
    File.write(File.join(output, 'report.md'), ['# 思考等级选择器真实终端验收', '', "结果：#{result[:passed] ? 'PASS' : 'FAIL'}", '', *result[:checks].map { |check| "- #{check}" }, *(result[:error] ? [result[:error]] : [])].join("\n"))
    FileUtils.remove_entry(root) if result[:passed]
    puts "Reasoning picker: #{result[:passed] ? 'PASS' : 'FAIL'} (#{result[:checks].length} checks)"
    result[:passed]
  end
end

if $PROGRAM_NAME == __FILE__
  exit(ReasoningPickerAcceptance.run(File.realpath(ARGV.fetch(0)), File.expand_path(ARGV.fetch(1))) ? 0 : 1)
end
