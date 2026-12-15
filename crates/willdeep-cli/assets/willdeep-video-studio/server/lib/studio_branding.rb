# frozen_string_literal: true

require_relative "ffmpeg_tool"
require_relative "studio_assets"

# Optional, persistent identity layer. Reserve space before fitting the input
# video, titles and subtitles: no face should cover a tutorial or a screen grab.
class StudioBranding
  attr_reader :content_height, :content_y

  def initialize(options, width, height)
    @options = options || {}
    @avatar = @options["avatarId"].to_s
    @w = width
    @brand, @slogan, @presenter, @role = %w[brand slogan presenter role].map do |key|
      @options[key].to_s.gsub(/[[:cntrl:][:space:]]+/, " ").strip
    end
    @content_height, @content_y = height, 0
    return unless enabled?

    position = @options.fetch("position", "top-right")
    @left = position.end_with?("left")
    short = [width, height].min
    @margin = (short * 0.04 / 2).round * 2
    @diameter = @avatar.empty? ? 0 : (short * number("size", 0.18, 0.1, 0.32) / 2).round * 2
    @x = @left ? @margin : width - @margin - @diameter
    @band = [@diameter + 2 * @margin, text_height].max
    @content_height = height - @band
    @content_y = @band if position.start_with?("top")
    @y = @content_y.zero? ? @content_height : 0
    @avatar_y = @y + (@band - @diameter) / 2
  end

  def enabled?
    [@avatar, @brand, @slogan, @presenter, @role].any? { |s| !s.empty? }
  end

  def prepare(assets, dir, duration, fps, art)
    @layer = File.join(dir, "identity.png")
    rows(art)
    watermark(art) if @options["watermark"] == true && !@brand.empty?
    unless @avatar.empty?
      portrait(assets, dir, duration, fps)
      art.ring(@x + @diameter / 2, @avatar_y + @diameter / 2, @diameter / 2 + 2, 5, "FFFCF6", 0.95)
    end
    art.save_layer(@layer)
  end

  def overlay(inputs, filters, cursor, fps)
    i = inputs.count("-i")
    inputs.concat(["-i", @layer])
    filters << "[scene][#{i}:v]overlay=0:0[#{@avatar.empty? ? 'film' : 'signed'}]"
    return if @avatar.empty?

    # Each cut seeks into a single CFR timeline, never restarting the speaker.
    # The last decoded frame holds when their video ends before the master.
    start = [cursor, @last_frame].min
    inputs.concat(["-ss", format("%.6f", start.fdiv(fps))]) if start.positive?
    inputs.concat(["-i", @portrait])
    d = @diameter
    filters << "color=s=#{d}x#{d}:r=#{fps},trim=end_frame=1,format=gray," \
               "geq=lum='255*clip((W+1)/2-hypot(X+0.5-W/2,Y+0.5-H/2),0,1)'[mask]"
    filters << "[#{i + 1}:v][mask]alphamerge[avatar]"
    filters << "[signed][avatar]overlay=#{@x}:#{@avatar_y}:eof_action=repeat[film]"
  end

  private

  def number(key, fallback, low, high)
    Float(@options.fetch(key, fallback)).clamp(low, high)
  end

  def text_height
    return 0 if [@brand, @slogan, @presenter, @role].all?(&:empty?)

    long = @slogan.length > 22 || @role.length > 20
    long ? 178 : 140
  end

  def rows(art)
    groups = [[@brand, @slogan], [@presenter, @role]].reject { |pair| pair.all?(&:empty?) }
    return if groups.empty?

    groups.reverse! if @left
    art.rect(0, @y, @w, @band, "071527", 0.81)
    gap = @diameter.zero? ? 0 : @diameter + 36
    left = @margin + (@left ? gap : 0)
    available = @w - 2 * @margin - gap
    split = groups.size == 2
    # A slogan can be longer than a person's name. Allocate more space to
    # the publication when both are present, mirroring with the avatar.
    first = split ? (available * (@left ? 0.43 : 0.57)).floor : available
    groups.each_with_index do |(primary, secondary), index|
      column = index.zero? ? first : available - first
      width = column - 36
      primary, secondary = secondary, "" if primary.empty?
      head, hs, hp = art.lines(primary, 38, @band * 0.46, width)
      sub, ss, sp = secondary.empty? ? [[], 0, 0] : art.lines(secondary, 27, @band * 0.42, width)
      top = @y + (@band - head.size * hp - sub.size * sp) / 2
      art.rect(left, top + 4, 4, head.size * hp + sub.size * sp - 8, "8EF2CE")
      head.each_with_index { |s, n| art.text(s, left + 20, top + (n + 0.5) * hp, hs, "FFFCF6", "left", width) }
      top += head.size * hp
      sub.each_with_index { |s, n| art.text(s, left + 20, top + (n + 0.5) * sp, ss, "B8E4DD", "left", width) }
      left += column
    end
  end

  # Opt-in only. Keep the additional signature off the center, highlights,
  # caption rows and the controls at the very bottom of a phone player.
  def watermark(art)
    limit = (@w * 0.28).to_i
    width = [(art.units(@brand) * 34).ceil, limit].min
    x = @w - @margin - width
    y = @content_y + (@content_height * 0.415).round
    art.text(@brand, x + 1, y + 2, 34, "071527", "left", width, 0.22)
    art.text(@brand, x, y, 34, "FFFFFF", "left", width, 0.20)
  end

  # Normalize once, at avatar size. Crop expressions operate after ffmpeg's
  # autorotation, using the same normalized center as the editor preview.
  def portrait(assets, dir, duration, fps)
    kind = assets.fetch(@avatar)["kind"]
    raise ArgumentError, "头像请选择图片或视频。" unless %w[image video].include?(kind)

    moving = kind == "video" && @options["avatarMode"] == "live"
    @portrait = File.join(dir, moving ? "speaker.mp4" : "speaker.png")
    zoom = number("zoom", 1, 1, 4)
    x = number("cropX", 0.5, 0, 1)
    y = number("cropY", 0.5, 0, 1)
    filters = ["crop=w='max(1,trunc(min(iw,ih)/#{zoom}))':h=ow:" \
               "x='clip(iw*#{x}-ow/2,0,iw-ow)':y='clip(ih*#{y}-oh/2,0,ih-oh)':exact=1",
               "scale=#{@diameter}:#{@diameter}:flags=lanczos", "setsar=1"]
    command = [FFmpegTool.find("ffmpeg"), "-nostdin", "-y", "-threads", "2", *StudioAssets::INPUT_OPTIONS]
    if kind == "video" && !moving
      seconds = Float(@options.fetch("frameSec", 0))
      lead = [seconds, 1.0].min
      command += ["-ss", format("%.6f", seconds - lead)]
      filters += ["setpts=PTS-STARTPTS", "fps=#{fps}", "tpad=stop_mode=clone:stop=#{fps + 1}", "trim=start_frame=#{(lead * fps).round}"]
    elsif moving
      filters += ["setpts=PTS-STARTPTS", "fps=#{fps}", "format=yuv420p"]
    end
    command += ["-i", assets.path(@avatar), "-an", "-map", "0:V:0", "-vf", filters.join(","), "-map_metadata", "-1"]
    command += moving ? ["-t", duration.to_s, "-c:v", "libx264", "-threads", "3", "-crf", "12", "-preset", "veryfast"] : ["-frames:v", "1", "-threads", "1"]
    FFmpegTool.run!([*command, @portrait])
    info = FFmpegTool.probe(@portrait)
    raise ArgumentError, "头像画面不可用，请检查素材或选择其他静帧。" unless info && info["hasVideo"]

    @last_frame = moving ? [(info["durationMs"].to_f * fps / 1000).round - 1, 0].max : 0
  end
end
