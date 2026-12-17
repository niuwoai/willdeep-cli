# frozen_string_literal: true

require "fileutils"
require "json"
require "securerandom"
require "time"
require_relative "sqlite_db"
require_relative "qa_remediation"
require_relative "clip_trim"

class VideoStore
  VERSION = 1
  STORAGE_SCHEMA_VERSION = 2
  # 超出上限时只淘汰可有可无的记录（失败、取消），最旧的先走；完成的、在途的、草稿一律
  # 保留——镜头的「已选成片」、整集合成与导出都靠这些记录找到片段。此前按新旧一刀切
  # 截到 500 条：2026-09-27 一部 24 集的剧经过几轮服务商故障与排队重试，500 条里 325 条
  # 是失败记录，早期完成的成片记录连同另一部剧的全部任务被挤掉，合成时找不到片段。
  MAX_JOBS = 2_000
  DISPOSABLE_STATES = %w[failed cancelled canceled].freeze
  ACTIVE_STATES = %w[submitting queued in_progress].freeze
  # 自动清理门槛：过旧的失败/取消记录与回收站记录按时间自动淘汰，不无限堆积。
  DISPOSABLE_RETENTION_DAYS = 14
  RECYCLE_RETENTION_DAYS = 30
  DEFAULT_PRUNE_DAYS = 30
  SQLITE_MARKER_STORAGE = "sqlite"
  SETTINGS_BATCH_SIZE = 400 # Two bind parameters per row, below SQLite's legacy 999 limit.

  # jobs 按新到旧排列。超出 limit 时从最旧的一端删可淘汰记录，删够为止；
  # 其余状态不删，所以结果可能仍多于 limit。
  def self.trim(jobs, limit = MAX_JOBS)
    overflow = jobs.length - limit
    return jobs if overflow <= 0

    doomed = {}
    jobs.reverse_each do |job|
      break if doomed.length >= overflow

      doomed[job.object_id] = true if DISPOSABLE_STATES.include?(job["state"].to_s)
    end
    jobs.reject { |job| doomed[job.object_id] }
  end

  DEFAULT_SETTINGS = {
    "assistantProviderID" => nil,
    "assistantModel" => nil,
    # 审核模型与界面语言由页面同步过来（0.23.0）。页面把审核模型存在宿主给页面
    # 的存储里，MCP 进程读不到；review.run 要用同一个模型、按同一种语言拼材料，
    # 算出来的内容指纹才和页面一致。
    "reviewProviderID" => nil,
    "reviewModel" => nil,
    "productionTextReviewUsePlanning" => false,
    "uiLocale" => "zh-Hans",
    "videoModel" => "MiniMax-H3",
    "duration" => 4,
    "width" => 832,
    "height" => 480,
    "inferenceSteps" => 20,
    "autoDownload" => true,
    "autoQA" => true,
    # 自动补救（0.38.0-rc1，docs/decisions/0004-qa-lessons.md）：成片质检发现这几类问题时，
    # episode.generate_videos 跑完自动加补救句重做，最多 remediateMaxRetries 次；都没过时
    # remediateAutoOverride 决定是否自动放行最好的那条（默认否，留给人决定）。
    "autoRemediate" => true,
    "remediateMaxRetries" => 2,
    "remediateCategories" => %w[scene_jump identity text_overlay],
    "remediateAutoOverride" => false,
    # 批量里逐镜并发（0.38.0-rc2，docs/decisions/0005-parallel-shot-pipelines.md）：整个插件进程里同时在跑的
    # 画面质检（宿主 ai.complete）与同时在生成的视频（批量提交的，含补救重拍）各最多几条。
    "qaConcurrency" => 2,
    "videoConcurrency" => 6,
    # 自动裁剪（0.39.0-rc1，docs/decisions/0007-clip-trim.md）：scene_jump 的切点之前那段够长、台词说得完时，
    # 补救先把成片裁到切点前（让出 trimMargin 秒），不重拍；裁完至少还剩 trimMinSeconds 秒。
    "autoTrim" => true,
    "trimMinSeconds" => ClipTrim::DEFAULT_MIN_SECONDS,
    "trimMargin" => ClipTrim::DEFAULT_MARGIN,
    # 候选图质检（0.40.0-rc1，docs/decisions/0008-candidate-image-qa.md）：新出的候选图逐张质检（imageAutoQA），
    # episode.generate_frames 自动选定推荐图（imageAutoSelect），一镜的候选全被拦截时带补救句重抽几轮（imageRetryOnBlock）。
    "imageAutoQA" => true,
    "imageAutoSelect" => true,
    "imageRetryOnBlock" => 1,
    # 专家席审稿（0.42.0-rc1，docs/decisions/0010-expert-panel-review.md）：进度与批量审核是否列出
    # 主框架与每一集的 panel 面。关掉后 review.run aspect=panel 仍可手动调。
    "panelReview" => true,
    # 宿主圆桌（0.43.0-rc1）：WillDeep 1.412.0-rc1 起专家席可以在宿主的圆桌页里开（看得见过程，调用更多）；
    # 关掉就走插件自己并行问专家的路。panelRounds 是宿主圆桌的讨论轮数（1～3）。
    "panelRoundtable" => true,
    "panelRounds" => 1
  }.freeze
  PANEL_ROUNDS_LIMIT = 3
  IMAGE_RETRY_ON_BLOCK_LIMIT = 2
  REMEDIATE_MAX_RETRIES_LIMIT = 5
  QA_CONCURRENCY_LIMIT = 4
  # 视频后端（Tsingfly Hub）单账号同时生成约 7～8 条、待处理任务上限约 100；一个进程最多占 20 条，
  # 页面与单个工具提交的不在这个名额里。
  VIDEO_CONCURRENCY_LIMIT = 20

  Unavailable = Class.new(StandardError)

  def initialize(path)
    @path = File.expand_path(path)
    @db_path = self.class.sqlite_path_for(@path)
    @settings_lock = Mutex.new
    @settings_cache = nil
    @db_lock = Mutex.new
    @db = nil
    @last_json_fp = nil
  end

  def self.sqlite_path_for(path)
    expanded = File.expand_path(path)
    return expanded if expanded.end_with?(".sqlite3")
    return expanded.sub(/\.json\z/, ".sqlite3") if expanded.end_with?(".json")

    "#{expanded}.sqlite3"
  end

  attr_reader :path, :db_path

  def close
    @db_lock.synchronize do
      @db&.close
      @db = nil
    end
  end

  def data
    return empty_data unless storage_exists?

    with_db do |db|
      {
        "version" => VERSION,
        "settings" => read_settings_from_db(db),
        "jobs" => query_jobs_from_db(db)
      }
    end
  end

  # 设置单独存在 SQLite settings 表里，按 data_version 缓存：跨进程写入会让 data_version 递增，
  # 本进程写入会显式清缓存。读设置不再解析任何任务记录。
  def settings
    return Marshal.load(Marshal.dump(DEFAULT_SETTINGS)) unless storage_exists?

    with_db do |db|
      key = [db.data_version, legacy_file_fingerprint]
      @settings_lock.synchronize do
        @settings_cache = [key, read_settings_from_db(db)] unless @settings_cache && @settings_cache[0] == key
        Marshal.load(Marshal.dump(@settings_cache[1]))
      end
    end
  end

  def settings_fingerprint
    stat = File.stat(@db_path)
    [stat.mtime.to_r, stat.size, stat.ino]
  rescue SystemCallError
    begin
      stat = File.stat(@path)
      [stat.mtime.to_r, stat.size, stat.ino]
    rescue SystemCallError
      nil
    end
  end

  def update_settings(changes)
    with_db(create: true) do |db|
      saved = nil
      db.transaction do
        current = read_settings_from_db(db)
        saved = normalize_settings(current.merge(changes))
        write_settings_to_db(db, saved)
      end
      invalidate_settings_cache!
      saved
    end
  end

  def jobs
    return [] unless storage_exists?

    with_db { |db| query_jobs_from_db(db) }
  end

  # 按筛选、搜索词、短剧/分集/镜头与分页在 SQLite 内直接查询，避免把几千条历史记录全量反序列化。
  def query_jobs(status: "all", query: nil, drama_id: nil, episode_id: nil, shot_id: nil, limit: nil, offset: 0)
    return { "jobs" => [], "total" => 0 } unless storage_exists?

    with_db do |db|
      clauses = []
      params = []

      if status == "recycle"
        clauses << "deleted_at IS NOT NULL AND deleted_at != ''"
      else
        clauses << "(deleted_at IS NULL OR deleted_at = '')"
        case status
        when "draft"
          clauses << "state = ?"
          params << "draft"
        when "active"
          clauses << "state IN ('submitting', 'queued', 'in_progress')"
        when "completed"
          clauses << "state = ?"
          params << "completed"
        when "failed"
          clauses << "state = ?"
          params << "failed"
        end
      end

      unless drama_id.to_s.empty?
        clauses << "drama_id = ?"
        params << drama_id.to_s
      end
      unless episode_id.to_s.empty?
        clauses << "episode_id = ?"
        params << episode_id.to_s
      end
      unless shot_id.to_s.empty?
        clauses << "shot_id = ?"
        params << shot_id.to_s
      end

      q = query.to_s.strip.downcase
      unless q.empty?
        pattern = "%#{escape_like(q)}%"
        clauses << "(LOWER(COALESCE(title, '')) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(prompt, '')) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(model, '')) LIKE ? ESCAPE '\\' OR LOWER(COALESCE(remote_id, '')) LIKE ? ESCAPE '\\' OR LOWER(state) LIKE ? ESCAPE '\\')"
        5.times { params << pattern }
      end

      where_sql = clauses.empty? ? "" : "WHERE #{clauses.join(' AND ')}"
      total = db.get_first_value("SELECT COUNT(*) FROM video_jobs #{where_sql}", params).to_i

      sql = +"SELECT payload_json FROM video_jobs #{where_sql} ORDER BY seq DESC"
      query_params = params.dup
      if limit && limit.to_i.positive?
        sql << " LIMIT ? OFFSET ?"
        query_params << limit.to_i
        query_params << [offset.to_i, 0].max
      end
      rows = db.execute(sql, query_params)
      { "jobs" => rows.map { |row| parse_job_json(row[0]) }.compact, "total" => total }
    end
  end

  def counts(drama_id: nil)
    empty = { "all" => 0, "recycle" => 0, "draft" => 0, "active" => 0, "completed" => 0, "failed" => 0 }
    return empty unless storage_exists?

    with_db do |db|
      where_sql = drama_id.to_s.empty? ? "" : "WHERE drama_id = ?"
      params = drama_id.to_s.empty? ? [] : [drama_id.to_s]
      row = db.get_first_row(<<~SQL, params)
        SELECT
          SUM(CASE WHEN deleted_at IS NULL OR deleted_at = '' THEN 1 ELSE 0 END) AS all_count,
          SUM(CASE WHEN deleted_at IS NOT NULL AND deleted_at != '' THEN 1 ELSE 0 END) AS recycle_count,
          SUM(CASE WHEN (deleted_at IS NULL OR deleted_at = '') AND state = 'draft' THEN 1 ELSE 0 END) AS draft_count,
          SUM(CASE WHEN (deleted_at IS NULL OR deleted_at = '') AND state IN ('submitting', 'queued', 'in_progress') THEN 1 ELSE 0 END) AS active_count,
          SUM(CASE WHEN (deleted_at IS NULL OR deleted_at = '') AND state = 'completed' THEN 1 ELSE 0 END) AS completed_count,
          SUM(CASE WHEN (deleted_at IS NULL OR deleted_at = '') AND state = 'failed' THEN 1 ELSE 0 END) AS failed_count
        FROM video_jobs
        #{where_sql}
      SQL
      return empty unless row

      {
        "all" => row[0].to_i,
        "recycle" => row[1].to_i,
        "draft" => row[2].to_i,
        "active" => row[3].to_i,
        "completed" => row[4].to_i,
        "failed" => row[5].to_i
      }
    end
  end

  def pending_download_count
    return 0 unless storage_exists?

    with_db do |db|
      db.get_first_value(<<~SQL).to_i
        SELECT COUNT(*) FROM video_jobs
        WHERE state = 'completed'
          AND (deleted_at IS NULL OR deleted_at = '')
          AND COALESCE(output_url, '') != ''
          AND COALESCE(output_path, '') = ''
          AND has_download_error = 0
      SQL
    end
  end

  def undownloaded_jobs(limit: nil)
    return [] unless storage_exists?

    with_db do |db|
      sql = +<<~SQL
        SELECT payload_json FROM video_jobs
        WHERE state = 'completed'
          AND (deleted_at IS NULL OR deleted_at = '')
          AND COALESCE(output_url, '') != ''
          AND COALESCE(output_path, '') = ''
          AND has_download_error = 0
        ORDER BY seq DESC
      SQL
      params = []
      if limit && limit.to_i.positive?
        sql << " LIMIT ?"
        params << limit.to_i
      end
      db.execute(sql, params).map { |row| parse_job_json(row[0]) }.compact
    end
  end

  def active_pollable_jobs(now: Time.now.utc.iso8601, limit: 20)
    return [] unless storage_exists?

    with_db do |db|
      rows = db.execute(<<~SQL, [now.to_s, limit.to_i])
        SELECT payload_json FROM video_jobs
        WHERE state IN ('submitting', 'queued', 'in_progress')
          AND COALESCE(remote_id, '') != ''
          AND COALESCE(next_poll_at, '') <= ?
        ORDER BY COALESCE(updated_at, '') ASC
        LIMIT ?
      SQL
      rows.map { |row| parse_job_json(row[0]) }.compact
    end
  end

  def interrupted_submissions
    return [] unless storage_exists?

    with_db do |db|
      rows = db.execute(<<~SQL)
        SELECT payload_json FROM video_jobs
        WHERE state = 'submitting'
          AND COALESCE(remote_id, '') = ''
      SQL
      rows.map { |row| parse_job_json(row[0]) }.compact
    end
  end

  def find_job(id)
    token = id.to_s.strip
    return nil if token.empty? || !storage_exists?

    with_db do |db|
      row = db.get_first_row(
        "SELECT payload_json FROM video_jobs WHERE id = ? OR remote_id = ? ORDER BY CASE WHEN id = ? THEN 0 ELSE 1 END, seq DESC LIMIT 1",
        [token, token, token]
      )
      row ? parse_job_json(row[0]) : nil
    end
  end

  def find_by_request_id(request_id)
    token = request_id.to_s.strip
    return nil if token.empty? || !storage_exists?

    with_db do |db|
      row = db.get_first_row("SELECT payload_json FROM video_jobs WHERE request_id = ? ORDER BY seq DESC LIMIT 1", [token])
      row ? parse_job_json(row[0]) : nil
    end
  end

  def add_job(attributes)
    reserve_job(attributes).first
  end

  # Reserve the request ID and convert a draft under the same SQLite write transaction.
  # A second worker must see the first submission before either makes a paid POST.
  def reserve_job(attributes, draft_id: nil, deduplicate: false)
    with_db(create: true) do |db|
      result = nil
      db.transaction do
        request_id = attributes["requestID"]
        if deduplicate && !request_id.to_s.empty?
          existing_row = db.get_first_row("SELECT payload_json FROM video_jobs WHERE request_id = ? ORDER BY seq DESC LIMIT 1", [request_id.to_s])
          if existing_row
            result = [parse_job_json(existing_row[0]), false]
            next
          end
        end

        now = Time.now.utc.iso8601
        if draft_id
          draft_row = db.get_first_row("SELECT seq, payload_json FROM video_jobs WHERE id = ? AND state = 'draft' LIMIT 1", [draft_id.to_s])
          if draft_row
            draft = parse_job_json(draft_row[1]).merge(attributes).merge("updatedAt" => now)
            upsert_job_row(db, draft, draft_row[0].to_i)
            result = [draft, true]
            next
          end
        end

        job = {
          "id" => SecureRandom.uuid,
          "remoteID" => nil,
          "provider" => "openai-videos-async",
          "state" => "draft",
          "progress" => 0,
          "createdAt" => now,
          "updatedAt" => now,
          "error" => nil,
          "outputURL" => nil,
          "outputPath" => nil,
          "downloadError" => nil,
          "ambiguousSubmission" => false
        }.merge(attributes)
        next_seq = db.get_first_value("SELECT COALESCE(MAX(seq), 0) + 1 FROM video_jobs").to_i
        upsert_job_row(db, job, next_seq)
        trim_db!(db)
        result = [job, true]
      end
      result
    end
  end

  def update_job(id, changes)
    token = id.to_s
    return nil if token.empty? || !storage_exists?

    with_db do |db|
      updated = nil
      db.transaction do
        row = db.get_first_row(
          "SELECT seq, payload_json FROM video_jobs WHERE id = ? OR remote_id = ? ORDER BY CASE WHEN id = ? THEN 0 ELSE 1 END, seq DESC LIMIT 1",
          [token, token, token]
        )
        next unless row

        job = parse_job_json(row[1]).merge(changes).merge("updatedAt" => Time.now.utc.iso8601)
        upsert_job_row(db, job, row[0].to_i)
        updated = job
      end
      updated
    end
  end

  def remove_job(id)
    token = id.to_s
    return nil if token.empty? || !storage_exists?

    with_db do |db|
      removed = nil
      db.transaction do
        row = db.get_first_row(
          "SELECT id, payload_json FROM video_jobs WHERE id = ? OR remote_id = ? ORDER BY CASE WHEN id = ? THEN 0 ELSE 1 END, seq DESC LIMIT 1",
          [token, token, token]
        )
        next unless row

        db.execute("DELETE FROM video_jobs WHERE id = ?", [row[0]])
        removed = parse_job_json(row[1])
      end
      removed
    end
  end

  # 手动或定时清理过早记录：保留在途任务与受保护的任务（例如镜头已选成片），
  # 清理超过 older_than_days 天的旧记录，以及失败/取消/回收站记录。
  def prune_jobs(older_than_days: DEFAULT_PRUNE_DAYS, include_completed: true, clear_failed: true, clear_recycled: true, protected_ids: [])
    return { "removed" => 0, "protectedSkipped" => 0, "remaining" => 0 } unless storage_exists?

    protected_set = {}
    Array(protected_ids).each { |id| protected_set[id.to_s] = true unless id.to_s.empty? }
    days = [older_than_days.to_i, 0].max
    cutoff = (Time.now.utc - days * 86_400).iso8601

    removed = 0
    protected_skipped = 0
    remaining = 0

    with_db do |db|
      db.transaction do
        rows = db.execute("SELECT id, state, deleted_at, updated_at, created_at FROM video_jobs")
        to_delete = []
        rows.each do |id, state, deleted_at, updated_at, created_at|
          next if ACTIVE_STATES.include?(state.to_s)

          is_recycled = !deleted_at.to_s.empty?
          is_disposable = DISPOSABLE_STATES.include?(state.to_s)
          stamp = effective_timestamp(is_recycled ? deleted_at : (updated_at || created_at))
          is_old = !stamp.nil? && stamp < cutoff

          candidate = (clear_recycled && is_recycled) ||
                      (clear_failed && is_disposable) ||
                      (is_old && (include_completed || is_disposable || is_recycled || state == "draft"))
          next unless candidate

          if protected_set[id.to_s]
            protected_skipped += 1
            next
          end
          to_delete << id
        end

        to_delete.each_slice(200) do |batch|
          placeholders = batch.map { "?" }.join(", ")
          db.execute("DELETE FROM video_jobs WHERE id IN (#{placeholders})", batch)
        end
        removed = to_delete.length
        remaining = db.get_first_value("SELECT COUNT(*) FROM video_jobs").to_i
      end
      db.execute_batch("VACUUM") if removed >= 100
    end

    { "removed" => removed, "protectedSkipped" => protected_skipped, "remaining" => remaining }
  end

  private

  def storage_exists?
    File.exist?(@db_path) || File.exist?(@path)
  end

  def invalidate_settings_cache!
    @settings_lock.synchronize { @settings_cache = nil }
  end

  def with_db(create: false)
    @db_lock.synchronize do
      if @db.nil? || @db.closed?
        FileUtils.mkdir_p(File.dirname(@db_path)) if create || storage_exists?
        @db = SqliteDB.new(@db_path)
        ensure_schema!(@db)
      end
      sync_legacy_json_if_needed!(@db)
      ensure_marker_json!(@db) if create
      yield @db
    end
  rescue SqliteDB::Error => error
    raise Unavailable, "video store is unreadable (#{error.class}: #{error.message})"
  end

  def ensure_schema!(db)
    db.execute_batch(<<~SQL)
      CREATE TABLE IF NOT EXISTS meta (
        key TEXT PRIMARY KEY,
        value TEXT
      );
      CREATE TABLE IF NOT EXISTS settings (
        key TEXT PRIMARY KEY,
        value_json TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS video_jobs (
        id TEXT PRIMARY KEY,
        seq INTEGER NOT NULL,
        remote_id TEXT,
        request_id TEXT,
        state TEXT NOT NULL,
        drama_id TEXT,
        episode_id TEXT,
        shot_id TEXT,
        deleted_at TEXT,
        output_url TEXT,
        output_path TEXT,
        has_download_error INTEGER NOT NULL DEFAULT 0,
        next_poll_at TEXT,
        title TEXT,
        prompt TEXT,
        model TEXT,
        created_at TEXT,
        updated_at TEXT,
        payload_json TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_video_jobs_seq ON video_jobs(seq DESC);
      CREATE INDEX IF NOT EXISTS idx_video_jobs_state_deleted_seq ON video_jobs(deleted_at, state, seq DESC);
      CREATE INDEX IF NOT EXISTS idx_video_jobs_drama_seq ON video_jobs(drama_id, deleted_at, seq DESC);
      CREATE INDEX IF NOT EXISTS idx_video_jobs_shot_seq ON video_jobs(shot_id, deleted_at, seq DESC);
      CREATE INDEX IF NOT EXISTS idx_video_jobs_remote_id ON video_jobs(remote_id);
      CREATE INDEX IF NOT EXISTS idx_video_jobs_request_id ON video_jobs(request_id);
      CREATE INDEX IF NOT EXISTS idx_video_jobs_pending_dl ON video_jobs(state, deleted_at, has_download_error, output_path, output_url);
    SQL
  end

  def legacy_file_fingerprint
    return nil if @path == @db_path

    stat = File.stat(@path)
    "#{stat.mtime.to_r}:#{stat.size}:#{stat.ino}"
  rescue SystemCallError
    nil
  end

  def sync_legacy_json_if_needed!(db)
    return if @path == @db_path

    fp = legacy_file_fingerprint
    return if fp.nil?
    return if @last_json_fp == fp

    recorded = db.get_first_value("SELECT value FROM meta WHERE key = 'legacy_json_fingerprint'")
    if recorded == fp
      @last_json_fp = fp
      return
    end

    db.transaction do
      recorded = db.get_first_value("SELECT value FROM meta WHERE key = 'legacy_json_fingerprint'")
      if recorded == fp
        @last_json_fp = fp
        next
      end

      parsed = parse_legacy_json_file!
      is_marker = parsed["storage"] == SQLITE_MARKER_STORAGE
      existing_job_count = db.get_first_value("SELECT COUNT(*) FROM video_jobs").to_i
      existing_settings_count = db.get_first_value("SELECT COUNT(*) FROM settings").to_i

      if existing_job_count.zero? && existing_settings_count.zero? && !is_marker
        write_settings_to_db(db, normalize_settings(parsed["settings"]))
        imported = normalize_jobs(parsed["jobs"])
        total = imported.length
        imported.each_with_index do |job, idx|
          upsert_job_row(db, job, total - idx)
        end
        prune_expired_in_tx!(db)
      else
        if !is_marker && existing_settings_count.zero? && parsed["settings"].is_a?(Hash) && !parsed["settings"].empty?
          write_settings_to_db(db, normalize_settings(parsed["settings"]))
        end
        raw_jobs = parsed["jobs"].is_a?(Array) ? parsed["jobs"] : []
        next_seq = db.get_first_value("SELECT COALESCE(MAX(seq), 0) FROM video_jobs").to_i
        raw_jobs.reverse_each do |job|
          next unless job.is_a?(Hash) && !job["id"].to_s.empty?
          exists = db.get_first_value("SELECT 1 FROM video_jobs WHERE id = ? LIMIT 1", [job["id"].to_s])
          next if exists

          next_seq += 1
          upsert_job_row(db, job, next_seq)
        end
      end

      db.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('legacy_json_fingerprint', ?)", [fp])
      @last_json_fp = fp
      invalidate_settings_cache!
    end
  end

  def ensure_marker_json!(db)
    return if @path == @db_path || File.exist?(@path)

    FileUtils.mkdir_p(File.dirname(@path))
    temporary = "#{@path}.#{Process.pid}.#{Thread.current.object_id}.tmp"
    payload = { "version" => STORAGE_SCHEMA_VERSION, "storage" => SQLITE_MARKER_STORAGE, "sqlitePath" => File.basename(@db_path), "jobs" => [] }
    File.write(temporary, JSON.pretty_generate(payload), perm: 0o600, encoding: "UTF-8")
    File.rename(temporary, @path)
    temporary = nil
    fp = legacy_file_fingerprint
    if fp
      db.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('legacy_json_fingerprint', ?)", [fp])
      @last_json_fp = fp
    end
  ensure
    File.delete(temporary) if temporary && File.exist?(temporary)
  end

  def parse_legacy_json_file!
    parsed = JSON.parse(File.read(@path, encoding: "UTF-8"))
    raise Unavailable, "video store is not a valid archive" unless parsed.is_a?(Hash)

    parsed
  rescue JSON::ParserError, EncodingError, SystemCallError, IOError => error
    raise Unavailable, "video store is unreadable (#{error.class})"
  end

  def read_settings_from_db(db)
    raw = {}
    db.execute("SELECT key, value_json FROM settings").each do |key, value_json|
      raw[key] = JSON.parse(value_json)
    rescue JSON::ParserError
      next
    end
    normalize_settings(raw)
  end

  def write_settings_to_db(db, normalized)
    # Settings are normalized from the current snapshot plus changes; never clear the table.
    normalized.to_a.each_slice(SETTINGS_BATCH_SIZE) do |batch|
      values = Array.new(batch.size, "(?, ?)").join(", ")
      bindings = batch.flat_map { |key, value| [key.to_s, JSON.generate(value)] }
      db.execute("INSERT OR REPLACE INTO settings (key, value_json) VALUES #{values}", bindings)
    end
  end

  def query_jobs_from_db(db)
    db.execute("SELECT payload_json FROM video_jobs ORDER BY seq DESC").map { |row| parse_job_json(row[0]) }.compact
  end

  def upsert_job_row(db, job, seq)
    db.execute(<<~SQL, [
      INSERT OR REPLACE INTO video_jobs (
        id, seq, remote_id, request_id, state, drama_id, episode_id, shot_id,
        deleted_at, output_url, output_path, has_download_error, next_poll_at,
        title, prompt, model, created_at, updated_at, payload_json
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    SQL
      job["id"].to_s,
      seq.to_i,
      blank_to_nil(job["remoteID"]),
      blank_to_nil(job["requestID"]),
      job["state"].to_s,
      blank_to_nil(job["dramaID"]),
      blank_to_nil(job["episodeID"]),
      blank_to_nil(job["shotID"]),
      blank_to_nil(job["deletedAt"]),
      blank_to_nil(job["outputURL"]),
      blank_to_nil(job["outputPath"]),
      job["downloadError"].nil? ? 0 : 1,
      blank_to_nil(job["nextPollAt"]),
      blank_to_nil(job["title"]),
      blank_to_nil(job["prompt"]),
      blank_to_nil(job["model"]),
      blank_to_nil(job["createdAt"]),
      blank_to_nil(job["updatedAt"]),
      JSON.generate(job)
    ])
  end

  def trim_db!(db, limit = MAX_JOBS)
    total = db.get_first_value("SELECT COUNT(*) FROM video_jobs").to_i
    prune_expired_in_tx!(db) if total > 200
    total = db.get_first_value("SELECT COUNT(*) FROM video_jobs").to_i
    overflow = total - limit
    return if overflow <= 0

    placeholders = DISPOSABLE_STATES.map { "?" }.join(", ")
    db.execute(<<~SQL, DISPOSABLE_STATES + [overflow])
      DELETE FROM video_jobs
      WHERE id IN (
        SELECT id FROM video_jobs
        WHERE state IN (#{placeholders})
        ORDER BY seq ASC
        LIMIT ?
      )
    SQL
  end

  def prune_expired_in_tx!(db)
    disposable_cutoff = (Time.now.utc - DISPOSABLE_RETENTION_DAYS * 86_400).iso8601
    recycle_cutoff = (Time.now.utc - RECYCLE_RETENTION_DAYS * 86_400).iso8601
    placeholders = DISPOSABLE_STATES.map { "?" }.join(", ")
    db.execute(<<~SQL, DISPOSABLE_STATES + [disposable_cutoff])
      DELETE FROM video_jobs
      WHERE state IN (#{placeholders})
        AND COALESCE(updated_at, created_at, '') != ''
        AND COALESCE(updated_at, created_at) < ?
    SQL
    db.execute(<<~SQL, [recycle_cutoff])
      DELETE FROM video_jobs
      WHERE deleted_at IS NOT NULL AND deleted_at != ''
        AND deleted_at < ?
    SQL
  end

  def parse_job_json(text)
    return nil if text.nil? || text.empty?

    JSON.parse(text)
  rescue JSON::ParserError
    nil
  end

  def blank_to_nil(value)
    token = value.to_s
    token.empty? ? nil : token
  end

  def escape_like(text)
    text.gsub(/[\\_%]/) { |match| "\\#{match}" }
  end

  def effective_timestamp(value)
    token = value.to_s.strip
    return nil if token.empty?

    Time.iso8601(token).utc.iso8601
  rescue ArgumentError
    begin
      Time.parse(token).utc.iso8601
    rescue ArgumentError
      nil
    end
  end

  def empty_data
    { "version" => VERSION, "settings" => DEFAULT_SETTINGS.dup, "jobs" => [] }
  end

  def normalize_settings(raw)
    value = raw.is_a?(Hash) ? DEFAULT_SETTINGS.merge(raw) : DEFAULT_SETTINGS.dup
    value["assistantProviderID"] = optional_string(value["assistantProviderID"])
    value["assistantModel"] = optional_string(value["assistantModel"])
    value["reviewProviderID"] = optional_string(value["reviewProviderID"])
    value["reviewModel"] = optional_string(value["reviewModel"])
    value["productionTextReviewUsePlanning"] = value["productionTextReviewUsePlanning"] == true
    value["uiLocale"] = value["uiLocale"] == "en" ? "en" : "zh-Hans"
    value["videoModel"] = clean_string(value["videoModel"], "MiniMax-H3", 160)
    # Hub 教程的合同区间是 4~15 秒（2026-09-17 核实）；低于 4 秒不受支持。
    value["duration"] = bounded_integer(value["duration"], 4, 15, 4)
    value["width"] = dimension(value["width"], 832)
    value["height"] = dimension(value["height"], 480)
    value["inferenceSteps"] = bounded_integer(value["inferenceSteps"], 1, 100, 20)
    value["autoDownload"] = value["autoDownload"] != false
    value["autoQA"] = value["autoQA"] != false
    value["autoRemediate"] = value["autoRemediate"] != false
    value["remediateMaxRetries"] = bounded_integer(value["remediateMaxRetries"], -1_000, 1_000, 2).clamp(0, REMEDIATE_MAX_RETRIES_LIMIT)
    categories = value["remediateCategories"]
    value["remediateCategories"] = if categories.is_a?(Array)
                                     categories.map(&:to_s).select { |name| QARemediation.regenerate?(name) }.uniq
                                   else
                                     DEFAULT_SETTINGS["remediateCategories"].dup
                                   end
    value["remediateAutoOverride"] = value["remediateAutoOverride"] == true
    value["qaConcurrency"] = bounded_integer(value["qaConcurrency"], -1_000, 1_000, DEFAULT_SETTINGS["qaConcurrency"]).clamp(1, QA_CONCURRENCY_LIMIT)
    value["videoConcurrency"] = bounded_integer(value["videoConcurrency"], -1_000, 1_000, DEFAULT_SETTINGS["videoConcurrency"]).clamp(1, VIDEO_CONCURRENCY_LIMIT)
    value["autoTrim"] = value["autoTrim"] != false
    value["trimMinSeconds"] = ClipTrim.min_seconds(value)
    value["trimMargin"] = ClipTrim.margin(value)
    value["imageAutoQA"] = value["imageAutoQA"] != false
    value["imageAutoSelect"] = value["imageAutoSelect"] != false
    value["imageRetryOnBlock"] = bounded_integer(value["imageRetryOnBlock"], -1_000, 1_000, DEFAULT_SETTINGS["imageRetryOnBlock"])
                                 .clamp(0, IMAGE_RETRY_ON_BLOCK_LIMIT)
    value["panelReview"] = value["panelReview"] != false
    value["panelRoundtable"] = value["panelRoundtable"] != false
    value["panelRounds"] = bounded_integer(value["panelRounds"], -1_000, 1_000, DEFAULT_SETTINGS["panelRounds"]).clamp(1, PANEL_ROUNDS_LIMIT)
    value
  end

  def normalize_jobs(raw)
    return [] unless raw.is_a?(Array)

    self.class.trim(raw.select { |job| job.is_a?(Hash) && !job["id"].to_s.empty? })
  end

  def optional_string(value)
    token = value.to_s.strip[0, 300]
    token.empty? ? nil : token
  end

  def clean_string(value, fallback, limit)
    token = value.to_s.strip[0, limit]
    token.empty? ? fallback : token
  end

  def allowed_integer(value, allowed, fallback)
    number = Integer(value)
    allowed.include?(number) ? number : fallback
  rescue ArgumentError, TypeError
    fallback
  end

  def bounded_integer(value, minimum, maximum, fallback)
    number = Integer(value)
    number.between?(minimum, maximum) ? number : fallback
  rescue ArgumentError, TypeError
    fallback
  end

  def dimension(value, fallback)
    number = bounded_integer(value, 32, 4096, fallback)
    normalized = number - (number % 32)
    normalized < 32 ? fallback : normalized
  end
end
