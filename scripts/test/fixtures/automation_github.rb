#!/usr/bin/env ruby
# frozen_string_literal: true

# Installed only in the disposable PATH of verify_automations.rb. Never invoke
# the real gh or use HTTP. Git itself can only talk to the local fixture repository.
require 'json'

abort 'unexpected fixture command' unless File.basename($PROGRAM_NAME) == 'gh'
if ARGV == ['--version']
  puts 'gh version fixture'
  exit
end
abort 'unexpected host' unless ARGV.take(4) == %w[api --hostname github.com --method]
method, endpoint = ARGV[4, 2]
fixture = ENV.fetch('AUTOMATION_FIXTURE_ROOT')
base = File.read(File.join(fixture, 'head')).strip
project = 'repos/fixture/replay'
receipt = File.join(fixture, 'pr.json')
visible = File.exist?(File.join(fixture, 'visible'))
batch = File.exist?(File.join(fixture, 'batch'))
pipeline = File.exist?(File.join(fixture, 'pipeline'))
checks = File.join(fixture, 'checks')
pr = JSON.parse(File.read(receipt)) if visible
revision = File.exist?(File.join(fixture, 'revised'))
if method == 'GET' && endpoint.start_with?("#{project}/pulls?head=fixture:willdeep/issue-7-")
  puts JSON.generate(pr ? [pr] : [])
  exit
end
if batch && pr && method == 'GET' && endpoint == "#{project}/pulls/12"
  puts JSON.generate(pr)
  exit
end
if batch && pr && method == 'PUT' && endpoint == "#{project}/pulls/12/merge"
  abort 'unexpected merge' unless !pr['merged'] && JSON.parse($stdin.read)['sha'] == pr.dig('head', 'sha')
  if pipeline
    abort 'premature merge' unless File.readlines(checks, chomp: true).take(3) == %w[pending success success]
    sha = pr.dig('head', 'sha')
    abort 'develop moved' unless system(ENV.fetch('AUTOMATION_FIXTURE_GIT'), '--git-dir', File.join(fixture, 'upstream.git'), 'update-ref', 'refs/heads/develop', sha, base)
    File.write(File.join(fixture, 'head'), sha)
  end
  File.write(receipt, JSON.generate(pr.merge('merged' => true, 'state' => 'closed')))
  File.open(File.join(fixture, 'writes'), 'a') { |log| log.puts 'merge' }
  puts JSON.generate(merged: true)
  exit
end
if method == 'POST' && endpoint == "#{project}/pulls" && (revision || batch)
  body = JSON.parse($stdin.read)
  branch = body.fetch('head')
  abort 'bad PR' unless branch.match?(/\Awilldeep\/issue-7-[0-9a-f]{32}\z/) && body['base'] == 'develop' && body['body'].end_with?(batch ? "Closes #7\nCloses #9" : 'Closes #7')
  File.open(File.join(fixture, 'writes'), 'a') { |log| log.puts 'pr' }
  sha = IO.popen([ENV.fetch('AUTOMATION_FIXTURE_GIT'), '--git-dir', File.join(fixture, 'upstream.git'), 'rev-parse', '--verify', "refs/heads/#{branch}"], &:read).strip
  abort 'missing branch' unless sha.match?(/\A[0-9a-f]{40}\z/)
  data = { number: 12, state: 'open', html_url: 'https://github.com/fixture/replay/pull/12',
           head: { repo: { id: 47 }, ref: branch, sha: sha }, base: { repo: { id: 47 }, ref: 'develop', sha: base } }
  if batch
    data.merge!(mergeable: true, mergeable_state: 'clean', draft: false, body: body.fetch('body'))
    File.write(receipt, JSON.generate(data))
    File.write(File.join(fixture, 'visible'), '1')
    puts JSON.generate(data)
    exit
  end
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
            if pipeline
              pending = !File.exist?(checks)
              check.merge!(status: 'IN_PROGRESS', conclusion: nil) if pending
              File.open(checks, 'a') { |log| log.puts(pending ? 'pending' : 'success') }
            end
            commit = { oid: head.fetch('sha'), statusCheckRollup: { contexts: { pageInfo: { hasNextPage: false }, nodes: [check] } } }
            pull = { state: 'OPEN', baseRefName: 'develop', baseRefOid: base, headRefName: head.fetch('ref'),
                     headRefOid: head.fetch('sha'), headRepository: { databaseId: 47 }, commits: { nodes: [{ commit: commit }] } }
            puts JSON.generate(data: { viewer: { login: 'fixture' }, repository: { databaseId: 47, pullRequest: pull } })
            exit
          end
          targeted = File.exist?(File.join(fixture, 'targeted'))
          if targeted
            abort 'unexpected selection' unless query.scan(/issue\(number:(\d+)\)/).flatten == ['9']
          end
          abort 'unexpected operation' unless query.start_with?('query(') && (query.include?('i7:issue(number:7)') || ((targeted || batch) && query.include?('i9:issue(number:9)')))
          empty = { pageInfo: { hasNextPage: false }, nodes: [] }
          issue = { id: 'issue-7', number: 7, state: 'OPEN', updatedAt: '2026-12-01T00:00:00Z',
                    url: 'https://github.com/fixture/replay/issues/7', title: '空列表计数多出一项',
                    body: 'count.py 返回 1，预期空列表返回 0。请运行 test_count.py 验证。',
                    labels: empty, comments: { totalCount: 0, nodes: [] }, closedByPullRequestsReferences: empty }
          issue[:body] += ' 请同时覆盖两个元素。' if revision
          issue[:closedByPullRequestsReferences] = empty.merge(nodes: [{ number: 12, repository: { databaseId: 47 } }]) if visible
          issue[:authorAssociation] = 'MEMBER'
          issue[:labels] = empty.merge(nodes: [{ name: 'willdeep-auto' }]) if pipeline
          other = issue.merge(number: 9, id: 'issue-9', title: '非空列表计数也不正确', url: 'https://github.com/fixture/replay/issues/9')
          other[:state] = 'CLOSED' if targeted
          { data: { viewer: { login: 'fixture' }, repository: { databaseId: 47, i7: issue, i9: other } } }
        else
          if method == 'GET' && endpoint.start_with?("#{project}/issues?state=open&") && endpoint.end_with?('&page=1')
            abort 'targeted scan must not fetch a page' if File.exist?(File.join(fixture, 'targeted'))
            batch ? [{ number: 9 }, { number: 7 }] : [{ number: 8, pull_request: {} }, { number: 7 }]
          else
            File.write(File.join(fixture, 'unexpected'), 'unexpected GitHub request')
            abort 'unexpected GitHub request'
          end
        end
puts JSON.generate(reply)
