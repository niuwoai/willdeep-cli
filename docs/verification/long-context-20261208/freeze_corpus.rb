#!/usr/bin/env ruby
# frozen_string_literal: true
# Preserve byte-identical synthetic prompts, independent of Ruby generator versions.
require 'json'
require 'digest'
require 'zlib'

output_path, baseline_path, source_path = ARGV
abort 'Usage: freeze_corpus.rb OUTPUT_JSONL_GZ BASELINE_JSON ORIGINAL_EVALUATE_RB' unless source_path
raise 'Output already exists' if File.exist?(output_path)
source = File.read(source_path, encoding: 'UTF-8')
marker = "\nFileUtils.mkdir_p(OUT)\n"
raise 'Missing generator boundary' unless source.include?(marker)
eval(source.split(marker, 2).first, TOPLEVEL_BINDING, source_path, 1)
baseline = JSON.parse(File.read(baseline_path, encoding: 'UTF-8'))
Zlib::GzipWriter.open(output_path) do |out|
  baseline.fetch('cases').each do |old|
    data = dataset(old.fetch('seed')).merge(seed: old.fetch('seed'))
    prompt = build_prompt(data, old.fetch('filler_records'))
    raise "Prompt mismatch: #{old['id']}" unless Digest::SHA256.hexdigest(prompt) == old.fetch('prompt_sha256')
    raise "Answer mismatch: #{old['id']}" unless data[:expected] == old.fetch('expected')
    out.write(JSON.generate(id: old.fetch('id'), prompt_sha256: old.fetch('prompt_sha256'), expected: old.fetch('expected'), request: { model: MODEL, messages: [{ role: 'user', content: prompt }], temperature: 0, reasoning_effort: 'none', max_tokens: OUTPUT_LIMIT, stream: false }) + "\n")
  end
end
puts JSON.generate(corpus_file: output_path, bytes: File.size(output_path), sha256: Digest::SHA256.file(output_path).hexdigest, exact_prompts: baseline.fetch('cases').length)
