# frozen_string_literal: true

# CMX 3600 picture EDL, non-drop-frame at Studio's fixed 30 fps. Each reel
# is the corresponding rendered silent shot (including effects), so no
# original source timebase or frame-rate conversion is assumed.
module StudioExchange
  module_function

  def timecode(frame)
    format("%02d:%02d:%02d:%02d", frame / 108000, frame / 1800 % 60, frame / 30 % 60, frame % 30)
  end

  def write(dir, shots)
    lines = ["TITLE: WILLDEEP", "FCM: NON-DROP FRAME", ""]
    shots.each_with_index do |shot, i|
      start, finish = shot.values_at("startFrame", "endFrameExclusive")
      codes = [0, finish - start, start, finish].map { |n| timecode(n) }
      lines << format("%03d  S%07d V     C        %s", i + 1, i + 1, codes.join(" "))
      lines << "* FROM CLIP NAME: #{shot.fetch('clip')}"
      lines << ""
    end
    File.binwrite(File.join(dir, "picture.edl"), lines.join("\r\n") + "\r\n")
    File.write(File.join(dir, "EDIT.txt"), <<~NOTE)
      画面时间线是 30 fps 非丢帧。将 shot-*.mp4 放入同一媒体池，导入 picture.edl，按片名重新链接。
      每段画面已包含字幕和转场。将 film.mp4 的混音从 00:00:00:00 放入音轨。
      需要更改字幕、转场或混音，请在短剧工坊导入原始私有 ZIP。
      Import picture.edl at 30 fps non-drop. Relink by clip name to shot-*.mp4.
      Captions and transitions are baked into the shots. Add the audio from film.mp4 at zero.
      For editable captions, transitions and mixing, import the original private ZIP into Studio.
    NOTE
    %w[picture.edl EDIT.txt]
  end
end
