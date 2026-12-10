#!/usr/bin/env ruby
# frozen_string_literal: true
# Update only our just-published article, guarded by its previous body hash.
source_path, article_path, expected_hash, output_dir = ARGV
abort 'Usage: update_article.rb CLIENT_SOURCE ARTICLE_MD EXPECTED_BODY_SHA256 OUTPUT_DIR' unless output_dir
source = File.read(source_path, encoding: 'UTF-8')
marker = "\nmode, article_path, output_dir = ARGV\n"
raise 'Missing client definition boundary' unless source.include?(marker)
eval(source.split(marker, 2).first, TOPLEVEL_BINDING, source_path, 1)
article = File.read(article_path, encoding: 'UTF-8')
match = article.match(/\A---\r?\n(.*?)\r?\n---\r?\n(.*)\z/m)
raise PublicationError, 'Missing frontmatter' unless match
metadata = YAML.safe_load(match[1], permitted_classes: [], permitted_symbols: [], aliases: false)
body = match[2].sub(/\A\r?\n/, '')
slug = File.basename(article_path, '.md')
client = BlogMcp.new
before = client.tool('read_article', { slug: slug })
raise PublicationError, 'Current body differs; refusing overwrite' unless Digest::SHA256.hexdigest(before.fetch('contentMd')) == expected_hash
raise PublicationError, 'Metadata differs; refusing overwrite' unless before['title'] == metadata['title'] && before['date'] == metadata['date'] && before['published'] == true
html = client.tool('preview_render', { content_md: body }, json: false)
plain = html.gsub(/<[^>]*>/, '')
raise PublicationError, 'Render verification failed' unless html.scan('<table').length == 2 && html.include?('<pre') && plain.match?(/11\s+paused\s+694/)
result = client.tool('patch_article', { slug: slug, content_md: body })
raise PublicationError, 'Update not acknowledged' unless result['ok']
after = client.tool('read_article', { slug: slug })
raise PublicationError, 'Saved body differs' unless after['contentMd'] == body && after['published'] == true
FileUtils.mkdir_p(output_dir)
receipt = { updated_at: Time.now.utc.iso8601, slug: slug, published: true, previous_body_sha256: expected_hash, markdown_sha256: Digest::SHA256.hexdigest(body), saved_markdown_matches: true, change: 'Narrower version-record example for mobile reading' }
File.write(File.join(output_dir, 'update-receipt.json'), JSON.pretty_generate(receipt) + "\n")
puts JSON.generate(receipt)
