# frozen_string_literal: true

require "fileutils"
require "json"
require "securerandom"
require "time"
require_relative "sqlite_db"

# 后台任务台账（0.36.0-rc1，决策见 docs/decisions/0003-background-jobs.md）。
#
# 已升级为 SQLite 存储（WAL 模式，索引查询与单行更新），自动兼容并迁移旧的
# background-jobs.json。生成队列页每 3/15 秒轮询 jobs.status 时只按索引读取最新 N 条
# 与状态计数，不再反复整文件读写 500 条带 items/result 的大 JSON。
class BackgroundJobStore
  VERSION = 1
  STORAGE_SCHEMA_VERSION = 2
  # 超出上限时只淘汰已结束的记录，最旧的先走；在途的一律保留。
  MAX_JOBS = 500
  TERMINAL_RETENTION_DAYS = 14
  ACTIVE_STATES = %w[queued running].freeze
  TERMINAL_STATES = %w[completed failed canceled interrupted].freeze
  STATES = (ACTIVE_STATES + TERMINAL_STATES).freeze
  SQLITE_MARKER_STORAGE = "sqlite"

  Unavailable = Class.new(StandardError)

  def initialize(path)
    @path = File.expand_path(path)
    @db_path = self.class.sqlite_path_for(@path)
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

  def jobs
    return [] unless storage_exists?

    with_db do |db|
      db.execute("SELECT payload_json FROM background_jobs ORDER BY seq DESC").map { |row| parse_job_json(row[0]) }.compact
    end
  end

  # 按筛选条件在 SQLite 中直接统计总数、分状态计数，并只反序列化 limit 条记录。
  def query_jobs(ids: [], drama_id: nil, episode_id: nil, kind: nil, state: nil, limit: 20)
    return { "jobs" => [], "counts" => {}, "total" => 0, "matchedIDs" => [] } unless storage_exists?

    with_db do |db|
      clauses = []
      params = []

      unless ids.empty?
        placeholders = ids.map { "?" }.join(", ")
        clauses << "id IN (#{placeholders})"
        params.concat(ids.map(&:to_s))
      end
      unless drama_id.to_s.empty?
        clauses << "drama_id = ?"
        params << drama_id.to_s
      end
      unless episode_id.to_s.empty?
        clauses << "episode_id = ?"
        params << episode_id.to_s
      end
      unless kind.to_s.empty?
        clauses << "kind = ?"
        params << kind.to_s
      end
      unless state.to_s.empty?
        case state.to_s
        when "active"
          clauses << "state IN ('queued', 'running')"
        when "finished"
          clauses << "state IN ('completed', 'failed', 'canceled', 'interrupted')"
        else
          clauses << "state = ?"
          params << state.to_s
        end
      end

      where_sql = clauses.empty? ? "" : "WHERE #{clauses.join(' AND ')}"
      counts = {}
      total = 0
      db.execute("SELECT state, COUNT(*) FROM background_jobs #{where_sql} GROUP BY state", params).each do |row_state, count|
        counts[row_state] = count.to_i
        total += count.to_i
      end

      matched_ids = if ids.empty?
                      []
                    else
                      db.execute("SELECT id FROM background_jobs #{where_sql}", params).map { |row| row[0] }
                    end

      sql = +"SELECT payload_json FROM background_jobs #{where_sql} ORDER BY seq DESC"
      query_params = params.dup
      if limit && limit.to_i.positive?
        sql << " LIMIT ?"
        query_params << limit.to_i
      end
      rows = db.execute(sql, query_params)
      {
        "jobs" => rows.map { |row| parse_job_json(row[0]) }.compact,
        "counts" => counts,
        "total" => total,
        "matchedIDs" => matched_ids
      }
    end
  end

  def active_for_drama(drama_id)
    token = drama_id.to_s
    return [] if token.empty? || !storage_exists?

    with_db do |db|
      rows = db.execute(
        "SELECT payload_json FROM background_jobs WHERE drama_id = ? AND state IN ('queued', 'running') ORDER BY seq DESC",
        [token]
      )
      rows.map { |row| parse_job_json(row[0]) }.compact
    end
  end

  def find(id)
    token = id.to_s
    return nil if token.empty? || !storage_exists?

    with_db do |db|
      row = db.get_first_row("SELECT payload_json FROM background_jobs WHERE id = ? LIMIT 1", [token])
      row ? parse_job_json(row[0]) : nil
    end
  end

  def add(attributes)
    with_db(create: true) do |db|
      job = nil
      db.transaction do
        now = Time.now.utc.iso8601(3)
        job = {
          "id" => "bg_#{SecureRandom.uuid}",
          "state" => "queued",
          "items" => [],
          "progress" => { "done" => 0, "total" => 0, "percent" => 0 },
          "result" => nil,
          "error" => nil,
          "cancelRequested" => false,
          "ownerPID" => Process.pid,
          "createdAt" => now,
          "updatedAt" => now,
          "startedAt" => nil,
          "finishedAt" => nil
        }.merge(attributes)
        next_seq = db.get_first_value("SELECT COALESCE(MAX(seq), 0) + 1 FROM background_jobs").to_i
        upsert_job_row(db, job, next_seq)
        trim_db!(db)
      end
      job
    end
  end

  # 在锁内取出一条记录的副本交给块修改，块的返回值不管；返回改后的记录，找不到返回 nil。
  def update(id)
    token = id.to_s
    return nil if token.empty? || !storage_exists?

    with_db do |db|
      updated = nil
      db.transaction do
        row = db.get_first_row("SELECT seq, payload_json FROM background_jobs WHERE id = ? LIMIT 1", [token])
        next unless row

        job = parse_job_json(row[1])
        next unless job

        yield job
        job["updatedAt"] = Time.now.utc.iso8601(3)
        upsert_job_row(db, job, row[0].to_i)
        updated = job
      end
      updated
    end
  end

  # 进程启动时调用：主人已经不在的 queued / running 记录标成 interrupted，未完成的逐项
  # 标 skipped（reason server_restarted）。返回被标记的条数。
  def recover(alive: ->(pid) { self.class.process_alive?(pid) })
    # 还没有台账就什么都不碰（不建目录、不建数据库）。
    return 0 unless storage_exists?

    with_db do |db|
      count = 0
      db.transaction do
        now = Time.now.utc.iso8601(3)
        rows = db.execute("SELECT seq, payload_json FROM background_jobs WHERE state IN ('queued', 'running')")
        rows.each do |seq, payload_json|
          job = parse_job_json(payload_json)
          next unless job && ACTIVE_STATES.include?(job["state"])

          owner = job["ownerPID"].to_i
          next if owner.positive? && owner != Process.pid && alive.call(owner)

          count += 1
          job["state"] = "interrupted"
          job["error"] = { "code" => "server_restarted",
                           "message" => "The plugin server stopped before this job finished. Work already recorded is kept; call the same tool again to continue (finished items are skipped)." }
          Array(job["items"]).each do |item|
            next unless item.is_a?(Hash) && %w[pending running waiting].include?(item["state"])

            item["state"] = "skipped"
            item["reason"] = "server_restarted"
          end
          job["finishedAt"] = now
          job["updatedAt"] = now
          upsert_job_row(db, job, seq.to_i)
        end
      end
      count
    end
  end

  def prune_old_jobs(older_than_days: TERMINAL_RETENTION_DAYS)
    return 0 unless storage_exists?

    cutoff = (Time.now.utc - [older_than_days.to_i, 0].max * 86_400).iso8601
    removed = 0
    with_db do |db|
      db.transaction do
        placeholders = TERMINAL_STATES.map { "?" }.join(", ")
        db.execute(<<~SQL, TERMINAL_STATES + [cutoff])
          DELETE FROM background_jobs
          WHERE state IN (#{placeholders})
            AND COALESCE(finished_at, updated_at, created_at, '') != ''
            AND COALESCE(finished_at, updated_at, created_at) < ?
        SQL
        removed = db.changes
      end
      db.execute_batch("VACUUM") if removed >= 50
    end
    removed
  end

  def self.process_alive?(pid)
    Process.kill(0, pid)
    true
  rescue Errno::ESRCH
    false
  rescue Errno::EPERM
    true
  end

  # jobs 按新到旧排列。超出 limit 时从最旧的一端删已结束的记录，删够为止。
  def self.trim(jobs, limit = MAX_JOBS)
    overflow = jobs.length - limit
    return jobs if overflow <= 0

    doomed = {}
    jobs.reverse_each do |job|
      break if doomed.length >= overflow

      doomed[job.object_id] = true if TERMINAL_STATES.include?(job["state"].to_s)
    end
    jobs.reject { |job| doomed[job.object_id] }
  end

  private

  def storage_exists?
    File.exist?(@db_path) || File.exist?(@path)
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
    raise Unavailable, "background job store is unreadable (#{error.class}: #{error.message})"
  end

  def ensure_schema!(db)
    db.execute_batch(<<~SQL)
      CREATE TABLE IF NOT EXISTS meta (
        key TEXT PRIMARY KEY,
        value TEXT
      );
      CREATE TABLE IF NOT EXISTS background_jobs (
        id TEXT PRIMARY KEY,
        seq INTEGER NOT NULL,
        kind TEXT,
        state TEXT NOT NULL,
        drama_id TEXT,
        episode_id TEXT,
        request_id TEXT,
        dedupe_key TEXT,
        owner_pid INTEGER,
        created_at TEXT,
        updated_at TEXT,
        finished_at TEXT,
        payload_json TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_bg_jobs_seq ON background_jobs(seq DESC);
      CREATE INDEX IF NOT EXISTS idx_bg_jobs_state_seq ON background_jobs(state, seq DESC);
      CREATE INDEX IF NOT EXISTS idx_bg_jobs_drama_state ON background_jobs(drama_id, state, seq DESC);
      CREATE INDEX IF NOT EXISTS idx_bg_jobs_request_id ON background_jobs(request_id);
      CREATE INDEX IF NOT EXISTS idx_bg_jobs_dedupe_key ON background_jobs(dedupe_key, state);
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
      existing_count = db.get_first_value("SELECT COUNT(*) FROM background_jobs").to_i

      if existing_count.zero? && !is_marker
        valid = parsed["jobs"].select { |job| job.is_a?(Hash) && !job["id"].to_s.empty? }
        imported = self.class.trim(valid)
        total = imported.length
        imported.each_with_index do |job, idx|
          upsert_job_row(db, job, total - idx)
        end
        prune_expired_in_tx!(db)
      else
        next_seq = db.get_first_value("SELECT COALESCE(MAX(seq), 0) FROM background_jobs").to_i
        parsed["jobs"].reverse_each do |job|
          next unless job.is_a?(Hash) && !job["id"].to_s.empty?
          exists = db.get_first_value("SELECT 1 FROM background_jobs WHERE id = ? LIMIT 1", [job["id"].to_s])
          next if exists

          next_seq += 1
          upsert_job_row(db, job, next_seq)
        end
      end

      db.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('legacy_json_fingerprint', ?)", [fp])
      @last_json_fp = fp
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
    raise Unavailable, "background job store is not a valid archive" unless parsed.is_a?(Hash) && parsed["jobs"].is_a?(Array)

    parsed
  rescue JSON::ParserError, EncodingError, SystemCallError, IOError => error
    raise Unavailable, "background job store is unreadable (#{error.class})"
  end

  def upsert_job_row(db, job, seq)
    db.execute(<<~SQL, [
      INSERT OR REPLACE INTO background_jobs (
        id, seq, kind, state, drama_id, episode_id, request_id, dedupe_key,
        owner_pid, created_at, updated_at, finished_at, payload_json
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    SQL
      job["id"].to_s,
      seq.to_i,
      blank_to_nil(job["kind"]),
      job["state"].to_s,
      blank_to_nil(job["dramaID"]),
      blank_to_nil(job["episodeID"]),
      blank_to_nil(job["requestID"]),
      blank_to_nil(job["dedupeKey"]),
      job["ownerPID"] ? job["ownerPID"].to_i : nil,
      blank_to_nil(job["createdAt"]),
      blank_to_nil(job["updatedAt"]),
      blank_to_nil(job["finishedAt"]),
      JSON.generate(job)
    ])
  end

  def trim_db!(db, limit = MAX_JOBS)
    total = db.get_first_value("SELECT COUNT(*) FROM background_jobs").to_i
    prune_expired_in_tx!(db) if total > 100
    total = db.get_first_value("SELECT COUNT(*) FROM background_jobs").to_i
    overflow = total - limit
    return if overflow <= 0

    placeholders = TERMINAL_STATES.map { "?" }.join(", ")
    db.execute(<<~SQL, TERMINAL_STATES + [overflow])
      DELETE FROM background_jobs
      WHERE id IN (
        SELECT id FROM background_jobs
        WHERE state IN (#{placeholders})
        ORDER BY seq ASC
        LIMIT ?
      )
    SQL
  end

  def prune_expired_in_tx!(db)
    cutoff = (Time.now.utc - TERMINAL_RETENTION_DAYS * 86_400).iso8601
    placeholders = TERMINAL_STATES.map { "?" }.join(", ")
    db.execute(<<~SQL, TERMINAL_STATES + [cutoff])
      DELETE FROM background_jobs
      WHERE state IN (#{placeholders})
        AND COALESCE(finished_at, updated_at, created_at, '') != ''
        AND COALESCE(finished_at, updated_at, created_at) < ?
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
end
