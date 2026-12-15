# frozen_string_literal: true

require "tmpdir"
require_relative "studio_delivery"
require_relative "caption_overlay"
require_relative "ffmpeg_tool"
require_relative "studio_assets"
require_relative "studio_branding"
require_relative "studio_mix"

# The shot files carry only picture. Encode the *whole* master track once, after
# joining the pictures, so the cuts never insert AAC padding or restart the song.
class StudioRenderer
  FPS = 30
  SIZES = { "9:16" => [1080, 1920], "16:9" => [1920, 1080], "1:1" => [1080, 1080] }.freeze

  attr_reader :parts, :reused

  def initialize(assets:, archive: nil, cache: nil)
    @cache, @parts, @reused = cache, [], 0
    @archive = archive
    @assets = assets
  end

  def render(plan, output_path)
    raise "请先安装 ffmpeg 和 ffprobe" unless FFmpegTool.available?

    width, height = SIZES.fetch(plan.fetch("aspectRatio"))
    shots = plan.fetch("shots")
    master = plan["audioId"].to_s
    audio = @assets.path(master) unless master.empty?
    destination = File.expand_path(output_path)
    Dir.mktmpdir("studio-render-", File.dirname(destination)) do |dir|
      branding = StudioBranding.new(plan["branding"], width, height)
      branding.prepare(@assets, dir, plan.fetch("durationSec"), FPS, Titles.new(width, height)) if branding.enabled?
      # On small viewports use a virtual canvas for the same typographic
      # proportions. Downsample the static layer only once, before looping.
      layout_h = [branding.content_height, 1080].max
      layout_w = (width * layout_h.fdiv(branding.content_height)).round
      mix = StudioMix.new(plan, @assets, dir, FPS)
      timed = TimedCaptions.new(plan["subtitles"], dir, width, branding, plan["captionPosition"])
      cursor = 0
      elapsed = 0.0
      files = shots.each_with_index.map do |shot, index|
        # Round the running position, not each cut. Otherwise a long MV drifts.
        elapsed += Float(shot.fetch("durationSec"))
        finish = (elapsed * FPS).round
        raise ArgumentError, "分镜时长不足一帧" unless finish > cursor

        part = "shot-#{index}.mp4"
        artwork = File.join(dir, "type-#{index}.png")
        # Keep a cache only during one review run. Every input to the layer
        # and encoder participates, including time offsets for live presenters.
        clip = File.join(dir, part)
        cues = timed.within(cursor, finish)
        outgoing = shots.dig(index + 1, "transition")
        if @cache
          key = Digest::SHA256.hexdigest(JSON.generate([plan.slice("mode", "title", "aspectRatio", "branding", "durationSec", "audioId"),
            shot, index, shots.size, cursor, finish, cues, outgoing, plan["captionPosition"], !Array(plan["subtitles"]).empty?]))
          pair = %w[mp4 png].map { |ext| File.join(@cache, "#{key}.#{ext}") }
        end
        if pair && pair.all? { |file| File.size?(file) }
          File.link(pair.first, clip)
          File.link(pair.last, artwork)
          @reused += 1
        else
          Titles.new(layout_w, layout_h).write(plan, index, artwork)
          encode(shot, plan["mode"], width, height, cursor, finish - cursor, index, index == shots.size - 1,
                 audio, artwork, clip, branding, timed, cues, outgoing)
          if pair
            File.link(clip, pair.first)
            File.link(artwork, pair.last)
          end
        end
        mix.source(shot, cursor, finish)
        @parts << pair if pair
        cursor = finish
        yield (90 * elapsed / plan.fetch("durationSec").to_f).round if block_given?
        "file '#{part}'"
      end
      list = File.join(dir, "sequence.txt")
      File.write(list, files.join("\n") + "\n")
      result = File.join(dir, "film.mp4")
      has_audio = mux(list, mix, cursor.fdiv(FPS), result)
      info = FFmpegTool.probe(result)
      unless info && info["width"] == width && info["height"] == height && info["hasAudio"] == has_audio &&
             (info["durationMs"].to_i - cursor * 1000.fdiv(FPS)).abs < 100
        raise "成片的画幅、时长或主音轨校验失败"
      end

      if @archive
        begin
          StudioDelivery.package(dir, plan, @assets, @archive)
        rescue StandardError => error
          warn "Studio archive failed (#{error.class})"
        end
      end
      File.rename(result, destination)
    end
    yield 100 if block_given?
    destination
  end

  private

  def ffmpeg(*args)
    FFmpegTool.run!([FFmpegTool.find("ffmpeg"), "-nostdin", "-y", "-v", "error", "-filter_complex_threads", "2", *args])
  end

  def encode(shot, mode, width, height, cursor, frames, index, last, audio, artwork, output, branding, timed, cues, outgoing)
    inputs = ["-framerate", FPS.to_s, "-i", artwork]
    filters = []
    if shot["assetId"].to_s.empty?
      background(inputs, filters, mode, width, height, index, audio, cursor, branding)
    else
      footage(inputs, filters, shot, width, height, index, frames, branding)
    end

    fade = [frames / 5, 6].min
    type = "[0:v]scale=#{width}:#{branding.content_height},format=yuva420p,loop=loop=-1:size=1:start=0,setpts=N/#{FPS}/TB"
    type += ",fade=in:n=#{fade}:alpha=1,fade=out:s=#{frames - fade}:n=#{fade}:alpha=1" if fade.positive?
    filters << "#{type}[type]"
    film = "[base][type]overlay=0:#{branding.content_y}:shortest=1,setsar=1,format=yuv420p"
    film += ",fade=in:n=#{fade}" if index.zero? && fade.positive?
    film += ",fade=out:s=#{frames - fade}:n=#{fade}" if last && fade.positive?
    # A dip is split equally around the existing cut. No overlap shortens
    # the film or moves the voice, music, avatar or subtitle timebase.
    if index.positive? && %w[white black].include?(shot["transition"])
      film += ",fade=in:n=#{fade}:color=#{shot['transition']}"
    end
    if %w[white black].include?(outgoing)
      film += ",fade=out:s=#{frames - fade}:n=#{fade}:color=#{outgoing}"
    end
    # Branding must survive chapter cuts and the opening / closing fades.
    filters << "#{timed.overlay(film, inputs, filters, cues)}[#{branding.enabled? ? 'scene' : 'film'}]"
    branding.overlay(inputs, filters, cursor, FPS) if branding.enabled?
    ffmpeg(*inputs, "-filter_complex", filters.join(";"), "-map", "[film]", "-an", "-frames:v", frames.to_s,
           "-c:v", "libx264", "-threads", "4", "-preset", "veryfast", "-crf", "18", "-map_metadata", "-1", output)
    # A seek past the last decodable picture can return success and an empty file.
    info = FFmpegTool.probe(output)
    unless info && info["hasVideo"] && (info["durationMs"].to_i - frames * 1000.fdiv(FPS)).abs < 20
      raise ArgumentError, "第 #{index + 1} 镜缺少可解码的画面，请检查素材或调早入点"
    end
  end

  def footage(inputs, filters, shot, w, h, index, frames, branding)
    id = shot.fetch("assetId")
    start = shot["startSec"].to_f
    asset = @assets.fetch(id)
    still = asset["kind"] == "image"
    raise ArgumentError, "分镜只能使用图片或视频" unless still || asset["kind"] == "video"

    # Decode a short lead-in so that an in-point between the final frame
    # and EOF still yields the last picture.
    trim = [(start * FPS).round, FPS].min
    seek = start - trim.fdiv(FPS)
    inputs.concat(StudioAssets::INPUT_OPTIONS)
    inputs.concat(["-ss", format("%.6f", seek)]) if !still && seek.positive?
    inputs.concat(["-i", @assets.path(id)])
    source = if still
               "trim=end_frame=1"
             else
               "setpts=PTS-STARTPTS,fps=#{FPS},tpad=stop_mode=clone:stop=#{frames + trim},trim=start_frame=#{trim},setpts=PTS-STARTPTS"
             end
    if shot["framing"] == "cover"
      # Crop the decoded source before scaling so even very wide panoramas
      # need no enormous intermediate frame. Account for non-square pixels.
      pixel_ratio = "if(gt(sar,0),sar,1)"
      compose = "[1:V:0]#{source},crop=w='min(iw,max(1,ih*#{w}/#{h}/#{pixel_ratio}))':" \
                "h='min(ih,max(1,iw*#{pixel_ratio}*#{h}/#{w}))':x=(iw-ow)/2:y=(ih-oh)/2:exact=1," \
                "scale=#{w}:#{h}:flags=lanczos,setsar=1"
    else
      # Fit preserves the entire source, extending the background under the
      # reserved identity strip with an out-of-focus copy.
      filters << "[1:V:0]#{source},split=2[bg][fg]"
      filters << "[bg]scale=#{w / 4}:#{h / 4},boxblur=16:2,eq=brightness=-0.18,scale=#{w}:#{h},setsar=1[wash]"
      filters << "[fg]scale=#{w}:#{branding.content_height}:force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1[fit]"
      compose = "[wash][fit]overlay=(W-w)/2:#{branding.content_y}+(#{branding.content_height}-h)/2"
    end
    if still
      # Oversample only the single source frame for subpixel motion.
      zoom = index.even? ? "1+0.045*on/#{frames}" : "1.045-0.045*on/#{frames}"
      compose += ",scale=iw*2:ih*2,format=yuv444p,zoompan=z='#{zoom}':x='(iw-iw/zoom)/2':y='(ih-ih/zoom)/2'" \
                 ":d=#{frames}:s=#{w}x#{h}:fps=#{FPS}"
    end
    filters << "#{compose}[base]"
  end

  def background(inputs, filters, mode, w, h, index, audio, cursor, branding)
    music = mode == "mv"
    wave = music && audio
    # Keep the light within the grooves on all three canvases. Alternate
    # direction at each cut, without relying on a random gradient seed.
    x = w / 8 + (index.even? ? -45 : 45)
    y = h / 8 + (index % 3 - 1) * 30
    palette = music ? "c0=0xD87E62:c1=0x953D62:c2=0x3F2754:c3=0x0B172B" :
                      "c0=0x105852:c1=0x0A3840:c2=0x082332:c3=0x061424"
    inputs.concat(["-f", "lavfi", "-i", "gradients=s=#{w / 4}x#{h / 4}:r=#{FPS}:n=4:seed=113:#{palette}" \
                  ":x0=#{x}:y0=#{y}:x1=#{w / 4 - 1}:y1=#{h / 4 - y}:speed=0.025:t=radial"])
    filters << "[1:v]scale=#{w}:#{h},format=yuv420p[#{wave ? 'art' : 'base'}]"
    return unless wave

    inputs.concat([*StudioAssets::INPUT_OPTIONS, "-ss", format("%.6f", cursor.fdiv(FPS)), "-i", audio])
    filters << "[2:a:0]aresample=48000,aformat=channel_layouts=mono,asetpts=N/SR/TB," \
               "showwaves=s=800x240:mode=cline:r=#{FPS}:scale=sqrt:colors=0xFFE6C9:draw=full,format=rgba[wave]"
    filters << "[art][wave]overlay=(W-w)/2:#{branding.content_y}+(#{branding.content_height}-h)/2:eof_action=pass[base]"
  end

  def mux(list, mix, duration, output)
    args = ["-f", "concat", "-safe", "1", "-i", list]
    has_audio = mix.append(args, duration)
    ffmpeg(*args, "-map", "0:v:0", "-c:v", "copy", "-t", format("%.6f", duration),
           "-map_metadata", "-1", "-movflags", "+faststart", output)
    has_audio
  end

  # One sparse PNG stream per shot, with transparent gaps. Shares a single
  # 30 fps clock with picture edits, even when a cue crosses a cut. The concat
  # demuxer only receives internally generated numeric names and durations.
  class TimedCaptions
    def initialize(cues, dir, width, branding, position = nil)
      @dir, @width = dir, width
      @height = [(branding.content_height * 0.15).round * 2, 380].min
      @y = branding.content_y + (branding.content_height * 0.84).round - @height
      @y = branding.content_y + (branding.content_height * 0.08).round if position == "upper"
      @timings = Array(cues).map do |cue|
        [(cue["startMs"] * FPS / 1000.0).round, (cue["endMs"] * FPS / 1000.0).round, cue]
      end
    end

    def within(first, last)
      return nil if @timings.empty?
      cursor = first
      layers = []
      @timings.each do |start, finish, cue|
        next if finish <= first || start >= last
        layers << [start - cursor, nil] if start > cursor
        cursor = [finish, last].min
        layers << [cursor - [first, start].max, cue]
      end
      layers << [last - cursor, nil] if cursor < last
      layers
    end

    def overlay(film, inputs, filters, cues)
      return film if !cues || cues.none?(&:last)

      frames = cues.map do |count, cue|
        name = "caption-#{Digest::SHA256.hexdigest(JSON.generate(cue))}.png"
        path = File.join(@dir, name)
        unless File.file?(path)
          layer = Titles.new(@width, @height)
          layer.subtitle(cue) if cue
          layer.save_layer(path)
        end
        "file '#{name}'\noption framerate #{FPS}\nduration #{format('%.6f', count.fdiv(FPS))}\n"
      end
      list = File.join(@dir, "captions.txt")
      File.write(list, frames.join)
      index = inputs.count("-i")
      # option framerate requires safe=0. No user text, paths or filenames
      # enter this file, and protocols are restricted to local PNG files.
      inputs.concat(["-f", "concat", "-safe", "0", "-protocol_whitelist", "file", "-i", list])
      filters << "#{film}[picture]"
      "[picture][#{index}:v]overlay=0:#{@y}:eof_action=repeat"
    end
  end

  # Homebrew's ffmpeg does not provide drawtext. Render the typography to a
  # transparent layer using AppKit (macOS) or ImageMagick with a CJK font.
  # Dialogue, song lyrics and model text never enter filter expressions.
  class Titles
    WHITE = "FFFCF6"
    GOLD = "FFDFB7"
    MINT = "8EF2CE"
    INK = "071527"

    def initialize(width, height)
      @w, @h, @marks = width, height, []
    end

    def write(plan, index, output)
      shot = plan.fetch("shots").fetch(index)
      @music = plan["mode"] == "mv"
      @footage = !shot["assetId"].to_s.empty?
      @title = clean(plan["title"])
      @label = clean(shot["label"])
      @highlight = clean(shot["highlight"])
      @timed = !Array(plan["subtitles"]).empty?
      @caption = @timed ? "" : clean(shot["caption"])
      @caption = @title if !@timed && @caption.empty? && !@footage && !@music
      @n = format("%02d", index + 1)
      @music ? music(index) : business(index, plan["shots"].length)
      save_layer(output)
    end

    def subtitle(cue)
      translated = clean(cue["translation"])
      width = @w - 192
      head = lines(clean(cue["text"]), 54, @h * (translated.empty? ? 0.85 : 0.45), width)
      blocks = [[*head, WHITE]]
      blocks << [*lines(translated, 38, @h * 0.4, width), GOLD] unless translated.empty?
      height = blocks.sum { |rows, _, pitch, _| rows.size * pitch }
      top = @h - height - 12
      rect(0, top - 12, @w, height + 24, INK, 0.79)
      blocks.each do |rows, size, pitch, color|
        rows.each do |row|
          text(row, @w / 2, top + pitch / 2, size, color, "center", width)
          top += pitch
        end
      end
    end

    def save_layer(output)
      if File.executable?("/usr/bin/osascript")
        # -e is always static. Pass the layout as JSON, never source code.
        spec = File.join(File.dirname(output), "layout.json")
        File.write(spec, JSON.generate([@w, @h, @marks]))
        FFmpegTool.run!(["/usr/bin/osascript", "-l", "JavaScript", "-e", JXA, spec, output], timeout: 30)
      else
        imagemagick(output)
      end
    end

    def clean(text)
      text.to_s.gsub(/[[:cntrl:]]/, " ").gsub(/[[:space:]]+/, " ").strip
    end

    def rect(x, y, w, h, color, alpha = 1.0)
      @marks << ["rect", color, alpha, x, y, w, h]
    end

    def ring(x, y, radius, thickness, color, alpha)
      @marks << ["ring", color, alpha, x, y, radius, thickness]
    end

    def text(value, x, y, size, color = WHITE, align = "left", width = nil, alpha = 1.0)
      return if value.empty?

      # Latin letters take less horizontal space than full-width ideographs.
      limit = width || (align == "center" ? @w - 184 : @w - 92 - x)
      size = [size, (limit / units(value)).floor].min
      @marks << ["text", color, alpha, x, y, size, align, value, limit]
    end

    def units(str)
      str.each_char.sum { |c| c.match?(/[a-z0-9 ,.]/) ? 0.6 : 1.0 }
    end

    # Balance short headlines around punctuation. Size the full block first,
    # so even the longest captions fit without cutting off the final row.
    def lines(str, desired, max_height, width)
      size = desired
      tokens = str.scan(/[0-9.,]{1,12}(?:\s?(?:万元|亿元|人次|%|％|元|万|人|单|天|次|家))?|[a-zA-Z$+\-]{1,12}|\X/)
      length = units(str)
      loop do
        rows = [String.new]
        capacity = width.fdiv(size)
        # Prefer a slightly smaller face to an orphaned final word.
        count = [(length / (capacity * 1.10)).ceil, 1].max
        target = (length / count).ceil
        tokens.each do |part|
          occupied = units(rows.last)
          phrase = occupied >= target * 0.8 && rows.last.end_with?("，", "。", "？", "！", "、", "：", "；")
          full = occupied + units(part) > capacity || (rows.size < count && (occupied >= target || phrase))
          if !rows.last.empty? && full && !part.match?(/\A[，。？！、；：,.)）”]/)
            rows << String.new
          end
          rows.last << part unless rows.last.empty? && part == " "
        end
        pitch = (size * 1.44).round
        return [rows, size, pitch] if (pitch * rows.size <= max_height && rows.size <= count) || size <= 16

        size -= 2
      end
    end

    def music(index)
      middle = @w / 2
      unless @footage
        # Fine concentric grooves around the live waveform.
        (0...12).each { |i| ring(middle, @h / 2, 176 + 14 * i, 1, GOLD, 0.34 - 0.018 * i) }
        rect(middle - 400, @h / 2, 800, 1, GOLD, 0.52)
      end
      if (!@footage || index.zero?) && @title != @caption
        rows, size, pitch = lines(@title, @footage ? 46 : 72, @h * 0.2, @w - 220)
        top = @h * (@footage ? 0.085 : 0.215)
        rect(0, top - 12, @w, rows.size * pitch + 24, INK, 0.6) if @footage && !@title.empty?
        rows.each_with_index { |s, i| text(s, middle, top + (i + 0.5) * pitch, size, WHITE, "center") }
      end
      return if @timed || (@caption.empty? && @label.empty?)

      center = @h * 0.77
      if @caption.empty?
        width = [(@w - 120), (units(@label) * 38 + 92).ceil].min
        rect(middle - width / 2, center - 44, width, 88, INK, 0.62) if @footage
        text(@label, middle, center, 38, GOLD, "center")
        return
      end

      rows, size, pitch = lines(@caption, 54, @h * 0.27, @w - 212)
      first = center - rows.size * pitch / 2
      rect(0, first - 68, @w, rows.size * pitch + 104, INK, 0.62) if @footage
      text(@label, middle, first - 32, 28, GOLD, "center")
      rows.each_with_index { |s, i| text(s, middle, first + (i + 0.5) * pitch, size, WHITE, "center") }
    end

    def business(index, count)
      if (!@footage || index.zero?) && @title != @caption
        rows, size, pitch = lines(@title, 36, @h * 0.13, @w - 240)
        top = @h * 0.082
        rect(0, top - 18, @w, rows.size * pitch + 36, INK, 0.78) if @footage
        rect(92, top + 6, 7, rows.size * pitch - 12, MINT)
        rows.each_with_index { |s, i| text(s, 128, top + (i + 0.5) * pitch, size) }
      end

      # An optional figure or equation is written by the editor. Never infer
      # amounts or drop units when rendering user-supplied business data.
      if !@highlight.empty?
        center = (@h * 0.315).round
        size = [(@h * 0.095).round, ((@w - 200) / units(@highlight)).floor].min
        rect(0, center - size * 0.8, @w, size * 1.6, INK, 0.78) if @footage
        text(@highlight, 92, center, size, MINT)
      end
      return if @timed
      rows, size, pitch = lines(@caption, @footage ? 54 : 78, @h * (@footage ? 0.28 : (@highlight.empty? ? 0.39 : 0.30)), @w - 224)
      first = @footage ? @h * 0.845 - rows.size * pitch : @h * 0.60 - rows.size * pitch / 2
      first = [first, @h * 0.41 + 96].max if !@highlight.empty? && !@footage
      rect(0, first - 110, @w, rows.size * pitch + 142, INK, 0.83) if @footage
      text(@n, 92, first - 57, 58, MINT)
      rect(193, first - 75, 2, 36, MINT, 0.6) unless @label.empty?
      text(@label, 225, first - 57, 38, MINT)
      rows.each_with_index { |s, i| text(s, 92, first + (i + 0.5) * pitch, size) }
      return if @footage

      rect(92, @h * 0.86, @w - 184, 3, WHITE, 0.24)
      rect(92, @h * 0.86, (@w - 184) * (index + 1).fdiv(count), 4, MINT)
    end

    def imagemagick(output)
      tool = FFmpegTool.find("magick") || FFmpegTool.find("convert")
      font = CaptionOverlay::FONT_FILES.find { |path| File.file?(path) }
      raise ArgumentError, "请安装 ImageMagick 和 Noto Sans CJK 中文字体以渲染字幕" unless tool && font

      args = [tool, "-size", "#{@w}x#{@h}", "xc:none", "-font", font]
      @marks.each do |kind, color, opacity, x, y, a, b, value|
        c = format("#%s%02x", color, (255 * opacity).round)
        case kind
        when "rect"
          args += ["-fill", c, "-stroke", "none", "-draw", "rectangle #{x},#{y} #{x + a - 1},#{y + b - 1}"]
        when "ring"
          args += ["-fill", "none", "-stroke", c, "-strokewidth", b.to_s, "-draw", "circle #{x},#{y} #{x + a},#{y}"]
        when "text"
          # Avoid @file indirection, %[fx:...] expansions and backslash escapes.
          literal = "\u200B" + value.gsub(/[\\%]/) { |char| char * 2 }
          align = b == "center"
          offset = format("%+d%+d", align ? 0 : x, (y - @h / 2).round)
          args += ["-fill", c, "-stroke", "none", "-gravity", align ? "Center" : "West", "-pointsize", a.to_s, "-annotate", offset, literal]
        end
      end
      FFmpegTool.run!([*args, "PNG32:#{output}"], timeout: 30)
    end

    JXA = <<~'JS'
      ObjC.import('AppKit');
      function run(argv) {
        const spec = JSON.parse(ObjC.unwrap($.NSString.stringWithContentsOfFileEncodingError(argv[0], $.NSUTF8StringEncoding, null)));
        const w = spec[0], h = spec[1];
        const rep = $.NSBitmapImageRep.alloc.initWithBitmapDataPlanesPixelsWidePixelsHighBitsPerSampleSamplesPerPixelHasAlphaIsPlanarColorSpaceNameBytesPerRowBitsPerPixel(
          null,w,h,8,4,true,false,$.NSDeviceRGBColorSpace,0,0);
        $.NSGraphicsContext.saveGraphicsState;
        $.NSGraphicsContext.setCurrentContext($.NSGraphicsContext.graphicsContextWithBitmapImageRep(rep));
        spec[2].forEach(function(mark) {
          const kind = mark[0], rgb = parseInt(mark[1], 16), x = mark[3], y = h - mark[4], a = mark[5], b = mark[6];
          const color = $.NSColor.colorWithCalibratedRedGreenBlueAlpha((rgb>>16)/255, ((rgb>>8)&255)/255, (rgb&255)/255, mark[2]);
          if (kind === 'rect') {
            color.setFill;
            $.NSBezierPath.bezierPathWithRect($.NSMakeRect(x, y-b, a, b)).fill;
          } else if (kind === 'ring') {
            color.setStroke;
            const path = $.NSBezierPath.bezierPathWithOvalInRect($.NSMakeRect(x-a, y-a, a*2, a*2));
            path.lineWidth = b;
            path.stroke;
          } else {
            const str = $(mark[7]);
            let size = a, attrs, bounds;
            do {
              let font = $.NSFont.fontWithNameSize('PingFangSC-Semibold', size);
              if (!font || font.isNil()) font = $.NSFont.boldSystemFontOfSize(size);
              attrs = $.NSDictionary.dictionaryWithObjectsForKeys($([font, color]), $([$.NSFontAttributeName, $.NSForegroundColorAttributeName]));
              bounds = str.sizeWithAttributes(attrs);
            } while (bounds.width > mark[8] && --size > 4);
            str.drawAtPointWithAttributes($.NSMakePoint(b === 'center' ? x-bounds.width/2 : x, y-bounds.height/2), attrs);
          }
        });
        $.NSGraphicsContext.restoreGraphicsState;
        const png = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $());
        if (!png.writeToFileAtomically(argv[1], true)) throw new Error('Cannot write titles');
      }
    JS
  end
end
