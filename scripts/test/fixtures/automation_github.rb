#!/usr/bin/env ruby
# frozen_string_literal: true

# Installed only in the disposable PATH of verify_automations.rb. Never invoke
# the real gh or use HTTP. Git itself can only talk to the local fixture repository.
require 'json'

if File.basename($PROGRAM_NAME) == 'git'
  if ARGV.take(2) == %w[remote get-url] && ARGV.last == 'upstream'
    puts 'https://github.com/fixture/replay.git'
    exit
  end
  exec({ 'GIT_ALLOW_PROTOCOL' => 'file' }, ENV.fetch('AUTOMATION_FIXTURE_GIT'), *ARGV)
end

abort 'unexpected fixture command' unless File.basename($PROGRAM_NAME) == 'gh'
abort 'unexpected host' unless ARGV.take(4) == %w[api --hostname github.com --method]
method, endpoint = ARGV[4, 2]
fixture = ENV.fetch('AUTOMATION_FIXTURE_ROOT')
base = File.read(File.join(fixture, 'head')).strip
project = 'repos/fixture/replay'
receipt = File.join(fixture, 'pr.json')
visible = File.exist?(File.join(fixture, 'visible'))
pr = JSON.parse(File.read(receipt)) if visible
revision = File.exist?(File.join(fixture, 'revised'))
if method == 'GET' && endpoint.start_with?("#{project}/pulls?head=fixture:willdeep/issue-7-")
  puts JSON.generate(pr ? [pr] : [])
  exit
end
if method == 'POST' && endpoint == "#{project}/pulls" && revision
  body = JSON.parse($stdin.read)
  branch = body.fetch('head')
  abort 'bad PR' unless branch.match?(/\Awilldeep\/issue-7-[0-9a-f]{32}\z/) && body['base'] == 'develop' && body['body'].end_with?('Closes #7')
  File.open(File.join(fixture, 'writes'), 'a') { |log| log.puts 'pr' }
  sha = IO.popen([ENV.fetch('AUTOMATION_FIXTURE_GIT'), '--git-dir', File.join(fixture, 'upstream.git'), 'rev-parse', '--verify', "refs/heads/#{branch}"], &:read).strip
  abort 'missing branch' unless sha.match?(/\A[0-9a-f]{40}\z/)
  data = { number: 12, state: 'open', html_url: 'https://github.com/fixture/replay/pull/12',
           head: { repo: { id: 47 }, ref: branch, sha: sha }, base: { repo: { id: 47 }, ref: 'develop', sha: base } }
  File.write(receipt, JSON.generate(data))
  abort 'simulate lost response before read-back'
end
reply = case [method, endpoint]
        when ['GET', 'user'] then { login: 'fixture' }
        when ['GET', project] then { id: 47, full_name: 'fixture/replay', default_branch: 'develop', fork: false }
        when ['GET', "#{project}/git/ref/heads/develop"]
          { ref: 'refs/heads/develop', object: { type: 'commit', sha: base } }
        when ['POST', 'graphql']
          query = JSON.parse($stdin.read).fetch('query')
          if pr && query.include?('pullRequest(number:12)')
            head = pr.fetch('head')
            check = { __typename: 'CheckRun', name: 'offline', status: 'COMPLETED', conclusion: 'SUCCESS' }
            commit = { oid: head.fetch('sha'), statusCheckRollup: { contexts: { pageInfo: { hasNextPage: false }, nodes: [check] } } }
            pull = { state: 'OPEN', baseRefName: 'develop', baseRefOid: base, headRefName: head.fetch('ref'),
                     headRefOid: head.fetch('sha'), headRepository: { databaseId: 47 }, commits: { nodes: [{ commit: commit }] } }
            puts JSON.generate(data: { viewer: { login: 'fixture' }, repository: { databaseId: 47, pullRequest: pull } })
            exit
          end
          abort 'unexpected operation' unless query.start_with?('query(') && query.include?('i7:issue(number:7)')
          empty = { pageInfo: { hasNextPage: false }, nodes: [] }
          issue = { id: 'issue-7', number: 7, state: 'OPEN', updatedAt: '2026-12-01T00:00:00Z',
                    url: 'https://github.com/fixture/replay/issues/7', title: '空列表计数多出一项',
                    body: 'count.py 返回 1，预期空列表返回 0。请运行 test_count.py 验证。',
                    labels: empty, comments: { totalCount: 0, nodes: [] }, closedByPullRequestsReferences: empty }
          issue[:body] += ' 请同时覆盖两个元素。' if revision
          issue[:closedByPullRequestsReferences] = empty.merge(nodes: [{ number: 12, repository: { databaseId: 47 } }]) if visible
          { data: { viewer: { login: 'fixture' }, repository: { databaseId: 47, i7: issue } } }
        else
          if method == 'GET' && endpoint.start_with?("#{project}/issues?state=open&") && endpoint.end_with?('&page=1')
            [{ number: 8, pull_request: {} }, { number: 7 }]
          else
            File.write(File.join(fixture, 'unexpected'), 'unexpected GitHub request')
            abort 'unexpected GitHub request'
          end
        end
puts JSON.generate(reply)
