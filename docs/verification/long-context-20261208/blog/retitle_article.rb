#!/usr/bin/env ruby
# frozen_string_literal: true
# Change only the title of the known article through its normal management API.
source_path, article_path, output_dir = ARGV
abort 'Usage: retitle_article.rb CLIENT_SOURCE ARTICLE_MD OUTPUT_DIR' unless output_dir
source = File.read(source_path, encoding: 'UTF-8')
marker = "\nmode, article_path, output_dir = ARGV\n"
raise 'Missing MCP client boundary' unless source.include?(marker)
eval(source.split(marker, 2).first, TOPLEVEL_BINDING, source_path, 1)
text = File.read(article_path, encoding: 'UTF-8')
match = text.match(/\A---\r?\n(.*?)\r?\n---\r?\n(.*)\z/m)
raise PublicationError, 'Missing article frontmatter' unless match
metadata = YAML.safe_load(match[1], permitted_classes: [], permitted_symbols: [], aliases: false)
body = match[2].sub(/\A\r?\n/, '')
slug = File.basename(article_path, '.md')
old_title = 'Qwen4 开到 384K 后，我又改回 256K 测了一遍'
new_title = metadata.fetch('title')
client = BlogMcp.new
before = client.tool('read_article', { slug: slug })
raise PublicationError, 'Unexpected current title' unless [old_title, new_title].include?(before['title'])
raise PublicationError, 'Archive and live body differ' unless before.fetch('contentMd') == body
raise PublicationError, 'Article metadata mismatch' unless before['published'] == true && before['date'] == metadata.fetch('date')
all = client.tool('list_articles', { only_published: false })
raise PublicationError, 'Another article already uses the new title' if all.any? { |entry| entry['slug'] != slug && entry['title'] == new_title }
result = client.tool('patch_article', { slug: slug, title: new_title })
raise PublicationError, 'Title update was not acknowledged' unless result['ok'] == true
after = client.tool('read_article', { slug: slug })
raise PublicationError, 'Updated title does not match' unless after['title'] == new_title
ignored = %w[title updatedAt]
raise PublicationError, 'Unexpected changes beyond title' unless before.reject { |key, _| ignored.include?(key) } == after.reject { |key, _| ignored.include?(key) }
FileUtils.mkdir_p(output_dir)
receipt = { updated_at: Time.now.utc.iso8601, slug: slug, previous_title: before['title'], title: new_title, published: after['published'], body_unchanged: after['contentMd'] == before['contentMd'], markdown_sha256: Digest::SHA256.hexdigest(body), url: "https://83d.me/#{metadata.fetch('date').tr('-', '/')}/#{slug}" }
File.write(File.join(output_dir, 'title-update-receipt.json'), JSON.pretty_generate(receipt) + "\n")
puts JSON.generate(receipt)
