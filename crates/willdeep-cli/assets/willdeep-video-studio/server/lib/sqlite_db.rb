# frozen_string_literal: true

require "fileutils"
require "fiddle"

# Zero-dependency SQLite3 wrapper compatible with both macOS system Ruby 2.6
# and Linux/macOS Ruby 3.x (CI has no runtime gems).
#
# Uses the `sqlite3` gem when available, otherwise binds directly to the
# system `libsqlite3` shared library via Ruby's stdlib Fiddle.
class SqliteDB
  Error = Class.new(StandardError)

  SQLITE_OK = 0
  SQLITE_BUSY = 5
  SQLITE_LOCKED = 6
  SQLITE_ROW = 100
  SQLITE_DONE = 101

  SQLITE_INTEGER = 1
  SQLITE_FLOAT = 2
  SQLITE_TEXT = 3
  SQLITE_BLOB = 4
  SQLITE_NULL = 5

  SQLITE_OPEN_READWRITE = 0x00000002
  SQLITE_OPEN_CREATE = 0x00000004
  SQLITE_OPEN_FULLMUTEX = 0x00010000

  BUSY_TIMEOUT_MS = 10_000
  LIBRARY_CANDIDATES = [
    "/usr/lib/libsqlite3.dylib",
    "libsqlite3.dylib",
    "libsqlite3.so.0",
    "/usr/lib/x86_64-linux-gnu/libsqlite3.so.0",
    "/usr/lib/aarch64-linux-gnu/libsqlite3.so.0",
    "libsqlite3.so"
  ].freeze

  class << self
    def backend_mode
      return @backend_mode if defined?(@backend_mode) && @backend_mode

      @backend_mode = if gem_available?
                        :gem
                      elsif fiddle_library
                        :fiddle
                      else
                        raise Error, "sqlite3 gem and libsqlite3 shared library are both unavailable"
                      end
    end

    def gem_available?
      return @gem_available if defined?(@gem_available)

      require "sqlite3"
      @gem_available = true
    rescue LoadError
      @gem_available = false
    end

    def fiddle_library
      return @fiddle_library if defined?(@fiddle_library)

      @fiddle_library = nil
      LIBRARY_CANDIDATES.each do |candidate|
        begin
          @fiddle_library = Fiddle.dlopen(candidate)
          break
        rescue Fiddle::DLError
          next
        end
      end
      @fiddle_library
    end

    def fiddle_api
      @fiddle_api ||= begin
        lib = fiddle_library
        raise Error, "libsqlite3 shared library is unavailable" unless lib

        vp = Fiddle::TYPE_VOIDP
        int = Fiddle::TYPE_INT
        i64 = Fiddle::TYPE_LONG_LONG
        dbl = Fiddle::TYPE_DOUBLE
        void = Fiddle::TYPE_VOID
        {
          open_v2: Fiddle::Function.new(lib["sqlite3_open_v2"], [vp, vp, int, vp], int),
          close_v2: Fiddle::Function.new(lib["sqlite3_close_v2"], [vp], int),
          busy_timeout: Fiddle::Function.new(lib["sqlite3_busy_timeout"], [vp, int], int),
          exec: Fiddle::Function.new(lib["sqlite3_exec"], [vp, vp, vp, vp, vp], int),
          free: Fiddle::Function.new(lib["sqlite3_free"], [vp], void),
          errmsg: Fiddle::Function.new(lib["sqlite3_errmsg"], [vp], vp),
          prepare_v2: Fiddle::Function.new(lib["sqlite3_prepare_v2"], [vp, vp, int, vp, vp], int),
          bind_null: Fiddle::Function.new(lib["sqlite3_bind_null"], [vp, int], int),
          bind_int64: Fiddle::Function.new(lib["sqlite3_bind_int64"], [vp, int, i64], int),
          bind_double: Fiddle::Function.new(lib["sqlite3_bind_double"], [vp, int, dbl], int),
          bind_text: Fiddle::Function.new(lib["sqlite3_bind_text"], [vp, int, vp, int, vp], int),
          step: Fiddle::Function.new(lib["sqlite3_step"], [vp], int),
          column_count: Fiddle::Function.new(lib["sqlite3_column_count"], [vp], int),
          column_name: Fiddle::Function.new(lib["sqlite3_column_name"], [vp, int], vp),
          column_type: Fiddle::Function.new(lib["sqlite3_column_type"], [vp, int], int),
          column_int64: Fiddle::Function.new(lib["sqlite3_column_int64"], [vp, int], i64),
          column_double: Fiddle::Function.new(lib["sqlite3_column_double"], [vp, int], dbl),
          column_text: Fiddle::Function.new(lib["sqlite3_column_text"], [vp, int], vp),
          column_bytes: Fiddle::Function.new(lib["sqlite3_column_bytes"], [vp, int], int),
          finalize: Fiddle::Function.new(lib["sqlite3_finalize"], [vp], int),
          changes: Fiddle::Function.new(lib["sqlite3_changes"], [vp], int)
        }.freeze
      end
    end
  end

  attr_reader :path, :backend

  def initialize(path, backend: nil)
    @path = File.expand_path(path)
    @backend = backend || self.class.backend_mode
    @mutex = Mutex.new
    @owner_thread = nil
    @lock_depth = 0
    @tx_depth = 0
    @closed = false
    @db = nil
    @handle = nil
    open_connection
  end

  def synchronize
    if @owner_thread == Thread.current
      @lock_depth += 1
      begin
        return yield
      ensure
        @lock_depth -= 1
      end
    end

    @mutex.synchronize do
      @owner_thread = Thread.current
      @lock_depth = 1
      begin
        yield
      ensure
        @lock_depth = 0
        @owner_thread = nil
      end
    end
  end

  def close
    synchronize do
      return if @closed

      @closed = true
      if @backend == :gem
        @db&.close
        @db = nil
      elsif @handle && !@handle.null?
        self.class.fiddle_api[:close_v2].call(@handle)
        @handle = nil
      end
    end
  end

  def closed?
    @closed
  end

  def execute_batch(sql)
    synchronize do
      ensure_open!
      if @backend == :gem
        wrap_gem_errors { @db.execute_batch(sql) }
      else
        fiddle_exec(sql)
      end
      true
    end
  end

  def execute(sql, params = [])
    synchronize do
      ensure_open!
      if @backend == :gem
        wrap_gem_errors { @db.execute(sql, params) }
      else
        fiddle_query(sql, params, as_hash: false)
      end
    end
  end

  def query_hashes(sql, params = [])
    synchronize do
      ensure_open!
      if @backend == :gem
        wrap_gem_errors do
          rows = []
          @db.prepare(sql) do |stmt|
            cols = stmt.columns
            stmt.execute(*params).each do |values|
              row = {}
              cols.each_with_index { |col, i| row[col] = values[i] }
              rows << row
            end
          end
          rows
        end
      else
        fiddle_query(sql, params, as_hash: true)
      end
    end
  end

  def get_first_row(sql, params = [])
    execute(sql, params).first
  end

  def get_first_value(sql, params = [])
    row = get_first_row(sql, params)
    row ? row.first : nil
  end

  def changes
    synchronize do
      ensure_open!
      if @backend == :gem
        @db.changes
      else
        self.class.fiddle_api[:changes].call(@handle)
      end
    end
  end

  def transaction(immediate: true)
    synchronize do
      ensure_open!
      if @tx_depth.positive?
        @tx_depth += 1
        begin
          return yield
        ensure
          @tx_depth -= 1
        end
      end

      execute_batch(immediate ? "BEGIN IMMEDIATE" : "BEGIN")
      @tx_depth = 1
      begin
        result = yield
        execute_batch("COMMIT")
        result
      rescue StandardError
        begin
          execute_batch("ROLLBACK")
        rescue StandardError
          nil
        end
        raise
      ensure
        @tx_depth = 0
      end
    end
  end

  def data_version
    get_first_value("PRAGMA data_version").to_i
  end

  private

  def wrap_gem_errors
    yield
  rescue StandardError => error
    raise error if error.is_a?(Error)
    raise Error, "#{error.class}: #{error.message}" if defined?(SQLite3::Exception) && error.is_a?(SQLite3::Exception)

    raise
  end

  def ensure_open!
    raise Error, "database is closed" if @closed
  end

  def open_connection
    FileUtils.mkdir_p(File.dirname(@path))
    existed = File.exist?(@path)
    if @backend == :gem
      self.class.gem_available? || raise(Error, "sqlite3 gem is unavailable")
      @db = SQLite3::Database.new(@path)
      @db.busy_timeout = BUSY_TIMEOUT_MS
    else
      api = self.class.fiddle_api
      ptr_buf = ("\0".b) * Fiddle::SIZEOF_VOIDP
      flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX
      rc = api[:open_v2].call(@path.encode("UTF-8"), ptr_buf, flags, Fiddle::NULL)
      addr = ptr_buf.unpack1(pointer_pack_format)
      @handle = addr.zero? ? Fiddle::NULL : Fiddle::Pointer.new(addr)
      if rc != SQLITE_OK
        msg = @handle.null? ? "open failed (code #{rc})" : fiddle_error_message
        api[:close_v2].call(@handle) unless @handle.null?
        @handle = nil
        raise Error, "sqlite open error: #{msg}"
      end
      api[:busy_timeout].call(@handle, BUSY_TIMEOUT_MS)
    end
    File.chmod(0o600, @path) if !existed && File.exist?(@path)
    configure_pragmas
  rescue StandardError => error
    raise error if error.is_a?(Error)

    raise Error, "#{error.class}: #{error.message}"
  end

  def configure_pragmas
    # WAL mode allows concurrent readers without blocking writers across processes.
    execute_batch(<<~SQL)
      PRAGMA journal_mode = WAL;
      PRAGMA synchronous = NORMAL;
      PRAGMA temp_store = MEMORY;
      PRAGMA foreign_keys = ON;
    SQL
  rescue StandardError => error
    # Some filesystems may disallow WAL; fall back gracefully to DELETE journal mode.
    warn "video-studio: sqlite pragma warning (#{error.message})"
  end

  def pointer_pack_format
    Fiddle::SIZEOF_VOIDP == 8 ? "Q" : "L"
  end

  def fiddle_error_message
    return "unknown sqlite error" if @handle.nil? || @handle.null?

    ptr = self.class.fiddle_api[:errmsg].call(@handle)
    return "unknown sqlite error" if ptr.null?

    ptr.to_s.force_encoding(Encoding::UTF_8)
  end

  def fiddle_exec(sql)
    api = self.class.fiddle_api
    err_buf = ("\0".b) * Fiddle::SIZEOF_VOIDP
    rc = api[:exec].call(@handle, sql.encode("UTF-8"), Fiddle::NULL, Fiddle::NULL, err_buf)
    if rc != SQLITE_OK
      err_addr = err_buf.unpack1(pointer_pack_format)
      if err_addr.zero?
        msg = fiddle_error_message
      else
        err_ptr = Fiddle::Pointer.new(err_addr)
        msg = err_ptr.to_s.force_encoding(Encoding::UTF_8)
        api[:free].call(err_ptr)
      end
      raise Error, "sqlite exec error (#{rc}): #{msg}"
    end
  end

  def fiddle_query(sql, params, as_hash:)
    api = self.class.fiddle_api
    utf8_sql = sql.encode("UTF-8")
    stmt_buf = ("\0".b) * Fiddle::SIZEOF_VOIDP
    rc = api[:prepare_v2].call(@handle, utf8_sql, utf8_sql.bytesize, stmt_buf, Fiddle::NULL)
    raise Error, "sqlite prepare error (#{rc}): #{fiddle_error_message}" unless rc == SQLITE_OK

    stmt_addr = stmt_buf.unpack1(pointer_pack_format)
    return [] if stmt_addr.zero?

    stmt = Fiddle::Pointer.new(stmt_addr)
    begin
      bind_params(api, stmt, params)
      col_count = api[:column_count].call(stmt)
      col_names = if as_hash
                    Array.new(col_count) do |i|
                      name_ptr = api[:column_name].call(stmt, i)
                      name_ptr.null? ? i.to_s : name_ptr.to_s.force_encoding(Encoding::UTF_8)
                    end
                  end
      rows = []
      loop do
        step_rc = api[:step].call(stmt)
        if step_rc == SQLITE_ROW
          if as_hash
            row = {}
            col_count.times { |i| row[col_names[i]] = read_column(api, stmt, i) }
            rows << row
          else
            rows << Array.new(col_count) { |i| read_column(api, stmt, i) }
          end
        elsif step_rc == SQLITE_DONE
          break
        else
          raise Error, "sqlite step error (#{step_rc}): #{fiddle_error_message}"
        end
      end
      rows
    ensure
      api[:finalize].call(stmt)
    end
  end

  def bind_params(api, stmt, params)
    transient = Fiddle::Pointer.new(-1)
    params.each_with_index do |value, index|
      slot = index + 1
      rc = case value
           when nil
             api[:bind_null].call(stmt, slot)
           when Integer
             api[:bind_int64].call(stmt, slot, value)
           when Float
             api[:bind_double].call(stmt, slot, value)
           when true
             api[:bind_int64].call(stmt, slot, 1)
           when false
             api[:bind_int64].call(stmt, slot, 0)
           else
             text = value.to_s.encode("UTF-8")
             api[:bind_text].call(stmt, slot, text, text.bytesize, transient)
           end
      raise Error, "sqlite bind error (#{rc}) at index #{slot}: #{fiddle_error_message}" unless rc == SQLITE_OK
    end
  end

  def read_column(api, stmt, index)
    case api[:column_type].call(stmt, index)
    when SQLITE_NULL
      nil
    when SQLITE_INTEGER
      api[:column_int64].call(stmt, index)
    when SQLITE_FLOAT
      api[:column_double].call(stmt, index)
    when SQLITE_TEXT
      ptr = api[:column_text].call(stmt, index)
      return "" if ptr.null?

      len = api[:column_bytes].call(stmt, index)
      len.zero? ? "" : ptr.to_str(len).force_encoding(Encoding::UTF_8)
    when SQLITE_BLOB
      ptr = api[:column_text].call(stmt, index)
      return "".b if ptr.null?

      len = api[:column_bytes].call(stmt, index)
      len.zero? ? "".b : ptr.to_str(len)
    else
      nil
    end
  end
end
