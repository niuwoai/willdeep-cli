#!/usr/bin/env ruby
# frozen_string_literal: true
# Single-article publication through the existing blog MCP API.
# Credentials are supplied by systemd EnvironmentFile, never printed or read here.
require 'json'
require 'yaml'
require 'net/http'
require 'uri'
require 'digest'
require 'fileutils'
require 'time'

class PublicationError < StandardError; end
class BlogMcp
  def initialize
    @token = ENV.fetch('MCP_TOKEN')
    raise PublicationError, 'MCP_TOKEN is empty' if @token.empty?
    @sequence = 0
    @session = nil
    request('initialize', { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 'ArticlePublisher', version: '1.0' } })
    request('notifications/initialized', {}, notification: true)
  end

  def request(method, params, notification: false)
    @sequence += 1
    payload = { jsonrpc: '2.0', method: method, params: params }
    payload[:id] = @sequence unless notification
    http = Net::HTTP.new('127.0.0.1', 19002, nil)
    http.open_timeout = 10
    http.read_timeout = 60
    req = Net::HTTP::Post.new('/mcp')
    req['Authorization'] = "Bearer #{@token}"
    req['Content-Type'] = 'application/json'
    req['Accept'] = 'application/json, text/event-stream'
    req['MCP-Protocol-Version'] = '2025-03-26'
    req['Mcp-Session-Id'] = @session if @session
    req.body = JSON.generate(payload)
    response = http.request(req)
    @session ||= response['Mcp-Session-Id']
    raise PublicationError, "MCP #{method}: HTTP #{response.code}" unless response.is_a?(Net::HTTPSuccess)
    return nil if notification

    text = response.body.to_s
    envelope = if response['Content-Type'].to_s.include?('text/event-stream')
                 text.lines.filter_map do |line|
                   next unless line.start_with?('data:')
                   JSON.parse(line.delete_prefix('data:').strip)
                 end.find { |item| item['id'] == @sequence }
               else
                 JSON.parse(text)
               end
    raise PublicationError, "MCP #{method}: missing JSON-RPC result" unless envelope
    raise PublicationError, "MCP #{method}: JSON-RPC error #{envelope.dig('error', 'code')}" if envelope['error']

    envelope.fetch('result')
  end

  def tool(name, arguments, json: true)
    result = request('tools/call', { name: name, arguments: arguments })
    raise PublicationError, "MCP tool #{name} failed" if result['isError']
    text = result.fetch('content').select { |part| part['type'] == 'text' }.map { |part| part.fetch('text') }.join("\n")
    json ? JSON.parse(text) : text
  end
end

mode, article_path, output_dir = ARGV
abort 'Usage: publish_article.rb check|publish ARTICLE_MD OUTPUT_DIR' unless %w[check publish].include?(mode) && output_dir
source = File.read(article_path, encoding: 'UTF-8')
match = source.match(/\A---\r?\n(.*?)\r?\n---\r?\n(.*)\z/m)
raise PublicationError, 'Missing YAML frontmatter' unless match
metadata = YAML.safe_load(match[1], permitted_classes: [], permitted_symbols: [], aliases: false)
body = match[2].sub(/\A\r?\n/, '')
slug = File.basename(article_path, '.md')
raise PublicationError, 'Invalid slug' unless slug.match?(/\A[a-z0-9]+(?:-[a-z0-9]+)*\z/)
raise PublicationError, 'Invalid date' unless metadata.fetch('date').match?(/\A\d{4}-\d{2}-\d{2}\z/)
arguments = {
  slug: slug, title: metadata.fetch('title'), date: metadata.fetch('date'), content_md: body,
  tags: metadata.fetch('tags'), category: metadata.fetch('category'), excerpt: metadata.fetch('excerpt'),
  published: true, pin: false
}
FileUtils.mkdir_p(output_dir)
client = BlogMcp.new
articles = client.tool('list_articles', { only_published: false })
raise PublicationError, 'Article listing is not an array' unless articles.is_a?(Array)
conflicts = articles.select { |entry| entry['slug'] == slug || entry['title'] == arguments[:title] }
raise PublicationError, 'Article slug or title already exists; refusing overwrite' unless conflicts.empty?
old_slug = 'basalt-qwen4-5070ti-long-context'
sentinel = articles.find { |entry| entry['slug'] == old_slug }
sentinel_before = sentinel ? client.tool('read_article', { slug: old_slug }) : nil
html = client.tool('preview_render', { content_md: body }, json: false)
raise PublicationError, 'Article tables did not render' unless html.scan('<table').length == 2
plain_html = html.gsub(/<[^>]*>/, '')
raise PublicationError, 'Code block did not render' unless html.include?('<pre') && plain_html.include?('revision=11')
File.write(File.join(output_dir, 'rendered-article.html'), html, encoding: 'UTF-8')
receipt = {
  checked_at: Time.now.utc.iso8601, mode: mode, slug: slug, title: arguments[:title],
  date: arguments[:date], existing_articles_including_drafts: articles.length,
  duplicate_slug_or_title: false, markdown_sha256: Digest::SHA256.hexdigest(body),
  table_count: html.scan('<table').length, preview_rendered: true,
  url: "https://83d.me/#{arguments[:date].tr('-', '/')}/#{slug}"
}
if mode == 'publish'
  latest = client.tool('list_articles', { only_published: false })
  raise PublicationError, 'Article appeared before publication; refusing overwrite' if latest.any? { |entry| entry['slug'] == slug || entry['title'] == arguments[:title] }
  response = client.tool('upsert_article', arguments)
  raise PublicationError, 'Write not acknowledged' unless response['ok'] == true && response['slug'] == slug
  saved = client.tool('read_article', { slug: slug })
  raise PublicationError, 'Saved body differs from archive' unless saved['contentMd'] == body
  raise PublicationError, 'Article is not published' unless saved['published'] == true
  raise PublicationError, 'Saved metadata differs' unless %w[title date tags category excerpt].all? { |key| saved[key] == arguments.fetch(key.to_sym) }
  visible = client.tool('list_articles', { only_published: true })
  raise PublicationError, 'Article missing from published listing' unless visible.any? { |entry| entry['slug'] == slug }
  sentinel_after = sentinel ? client.tool('read_article', { slug: old_slug }) : nil
  receipt.merge!(published: true, saved_markdown_matches: true, metadata_matches: true,
                 published_listing_contains_article: true,
                 previous_article_still_published: sentinel_after && sentinel_after['published'],
                 previous_article_body_unchanged: sentinel_before && sentinel_after && sentinel_before['contentMd'] == sentinel_after['contentMd'],
                 article_count_after: visible.length)
else
  receipt[:published] = false
end
File.write(File.join(output_dir, "#{mode}-receipt.json"), JSON.pretty_generate(receipt) + "\n")
puts JSON.generate(receipt)
