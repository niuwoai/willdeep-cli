# frozen_string_literal: true

# Keep stock searches independent of names, transcripts and file paths.
module StudioPlannerImagery
  THEMES = {
    /极光|aurora|northern lights/i => [
      ["冰原上空出现一线极光", "aurora ice landscape"], ["湖面的极光倒影", "aurora lake reflection"],
      ["极光飘过山顶", "aurora mountains"], ["极光在星空下渐隐", "northern lights timelapse"]],
    /月光|月亮|月夜|明月|弯月|moon/i => [
      ["圆月缓缓升起", "moonrise landscape"], ["月光铺在湖面", "moonlight lake"],
      ["薄云掠过月亮", "moon clouds timelapse"], ["远处的月牙", "crescent moon sky"]],
    /晨光|黎明|破晓|日出|朝霞|晨曦|sunrise|dawn/i => [
      ["山脊泛出微光", "mountain dawn"], ["金色晨光穿过树叶", "sunrise light trees"],
      ["太阳穿过薄雾", "sunrise mist"], ["朝阳照亮地平线", "sunrise horizon timelapse"]],
    /湖面|湖心|湖水|湖边|lake/i => [
      ["鸟瞰静谧湖岸", "lake aerial"], ["湖水荡起涟漪", "lake ripples"],
      ["晨雾笼罩湖面", "misty lake"], ["群山倒映在水中", "mountain lake reflections"]],
    /行星|星球|地球|太空|航天|宇航员|earth|planet|astronaut|spaceflight/i => [
      ["地球从黑暗中显现", "earth from space"], ["透过舷窗看地球", "astronaut space station"],
      ["星球表面移动的云层", "earth orbit"], ["从太空看日出", "orbital sunrise"]],
    /航拍云海|云海|云层|积云|clouds/i => [
      ["远景云层翻涌", "clouds timelapse"], ["近景飞越云层", "flying through clouds"],
      ["光线穿过云间", "sun rays clouds"], ["云海漫过山脊", "mountains above clouds"]],
    /灯塔|lighthouse/i => [
      ["航拍海岬上的灯塔", "coastal lighthouse aerial"], ["浪花击打灯塔下的岩岸", "lighthouse crashing waves"],
      ["仰拍塔顶灯光扫过海雾", "lighthouse beam fog"], ["暮色里远望灯塔剪影", "lighthouse sunset silhouette"]],
    /夜雨|雨夜|雨|\brain|drizzle/i => [
      ["夜雨落在街口", "rainy night street"], ["车窗上的水珠缓缓滑落", "rain drops window"],
      ["跟拍雨伞穿过街道", "umbrella walking rain"], ["积水中的灯影慢慢散开", "rain puddle reflections"]],
    /霓虹|城市夜景|都市夜色|neon|city lights/i => [
      ["高处俯瞰霓虹街区", "neon city aerial"], ["侧拍店面灯牌闪动", "neon sign flicker"],
      ["跟车穿过夜间街道", "night city driving"], ["远处霓虹渐渐失焦", "neon lights bokeh"]],
    /(?<![上花云])海|潮汐|潮起|潮落|浪花|沙滩|ocean|beach|coast|\bsea\b|waves/i => [
      ["航拍海浪沿弧形海岸铺开", "ocean coast aerial"], ["低机位看浪花漫过沙滩", "beach waves close up"],
      ["跟拍海鸟掠过海面", "seagull flying ocean"], ["远望退潮后的海平线", "ocean horizon sunset"]],
    /列车|火车|地铁|车站|\btrain|railway|subway/i => [
      ["列车缓缓驶进站台", "train arriving station"], ["特写车门合拢", "train doors closing"],
      ["隔着车窗看风景飞掠", "moving train window"], ["远景目送列车驶向天际", "train leaving landscape"]],
    /钢琴|琴键|piano/i => [
      ["侧逆光下的钢琴与琴凳", "grand piano sunlight"], ["手指落在琴键上", "piano hands close up"],
      ["侧面跟随演奏者起伏", "pianist playing side view"], ["琴键上的手缓缓抬起", "piano keys hands"]],
    /舞蹈|跳舞|舞者|danc/i => [
      ["舞者走入一束侧光", "dancer spotlight"], ["贴地跟拍舞步", "dancing feet close up"],
      ["全身镜头捕捉旋转", "dancer spinning"], ["逆光里舞者停住", "dancer silhouette"]],
    /演奏|乐队|演唱|舞台|摇滚|band|concert|rock music/i => [
      ["广角扫过舞台灯束", "concert stage lights"], ["特写吉他拨弦", "guitar strings close up"],
      ["鼓槌击落，镲片颤动", "drummer cymbal hit"], ["从观众席望向舞台", "concert crowd silhouette"]],
    /城市|都市|街头|街道|上海|\bcity\b|urban|street/i => [
      ["城市天际线渐入画面", "city skyline aerial"], ["低机位追随行人的脚步", "urban walking feet"],
      ["俯拍人流交错穿过路口", "busy city crossing"], ["楼宇间渐次亮灯", "city lights timelapse"]],
    /星空|银河|星辰|宇宙|星光|starry|stars|galaxy/i => [
      ["群山上方铺开星空", "stars over mountains"], ["树梢剪影映衬星光", "starry sky trees"],
      ["延时记录银河移动", "milky way timelapse"], ["远景星光渐隐", "night sky dawn"]],
    /落日|夕阳|日落|黄昏|晚霞|sunset|dusk/i => [
      ["远景暮色染红云层", "sunset clouds"], ["夕阳穿过枝叶", "sunset light trees"],
      ["逆光拍人走过落日", "walking silhouette sunset"], ["太阳沉入地平线", "sunset horizon timelapse"]],
    /山|森林|树木|山野|林间|forest|mountain|woods/i => [
      ["航拍云雾漫过山林", "misty mountain forest"], ["微距拍树叶上的露珠", "forest dew leaves"],
      ["跟拍穿过林间小径", "forest trail walking"], ["拉远看重叠的山脊", "mountain ridges sunset"]],
    /白雪|下雪|雪花|冬天|冰雪|雪地|snow|winter/i => [
      ["雪花落在路灯光晕里", "snowfall street light"], ["手心接住雪花", "snowflake hand close up"],
      ["围巾随脚步飘向身后", "walking winter snow"], ["拉远看雪地里的一行脚印", "footprints snow aerial"]],
    /花海|樱花|花瓣|春天|花田|开花|blossom|flowers|springtime/i => [
      ["晨雾里一片花田迎光绽放", "flower field sunrise"], ["微距凝望花瓣上的露珠", "flower dew macro"],
      ["镜头穿过飞舞的花瓣", "cherry blossoms petals falling"], ["晚风在花田里吹出波浪", "flowers wind sunset"]],
    /校园|毕业|青春|开学|school|campus|graduation/i => [
      ["阳光从树梢投向教学楼", "school campus sunlight"], ["翻过一页手写笔记", "notebook page turning"],
      ["骑车穿过绿荫小路", "students cycling campus"], ["空教室里最后一束阳光", "empty classroom sunset"]],
    /恋爱|爱情|爱人|牵手|情侣|love|romance|couple/i => [
      ["夕阳下两个人并肩等车", "couple waiting sunset"], ["指尖相触后牵起手", "couple holding hands"],
      ["侧拍两人迎风奔跑", "couple running together"], ["路灯下两个影子逐渐重合", "couple shadows street"]],
    /电音|电子|赛博|动感|高燃|edm|electronic|cyberpunk/i => [
      ["穿过蓝紫色的光隧道", "neon light tunnel"], ["光点随鼓声向镜头散开", "colorful particles burst"],
      ["光轨疾速掠过街区", "city light trails"], ["灯束收拢成远处的亮点", "laser beams dark"]],
    /水墨|古风|江南|古镇|古城|中国风|武侠|ancient china/i => [
      ["晨雾掠过青瓦屋脊", "chinese rooftops mist"], ["近景灯笼在风中轻摆", "chinese lantern wind"],
      ["小船划过石拱桥下", "chinese canal boat"], ["暮色下古城灯火倒映水面", "ancient town reflections"]],
    /公路|自驾|汽车|开车|highway|road trip|driving/i => [
      ["空旷公路延伸向远方", "open road aerial"], ["后视镜映出飞逝的风景", "car mirror reflection"],
      ["侧拍汽车驶过弯道", "car winding road"], ["车辆驶向暮色深处", "driving away sunset"]]
  }.freeze

  DEFAULT = [
    ["晨光落在空房间", "morning light room"], ["风吹起窗边的纱帘", "curtains blowing wind"],
    ["跟拍背影走向光亮", "walking towards sunlight"], ["窗外云影缓慢移动", "clouds through window"]
  ].freeze

  def self.locate(text)
    matches = []
    THEMES.each do |pattern, shots|
      position = text.to_s.index(pattern)
      matches << [position, shots] if position
    end
    matches.sort_by(&:first).map(&:last)
  end

  def self.pick(theme:, cue:, index:, count:)
    # Follow the specified progression, but a lyric or actual frame always wins.
    groups = locate(theme)
    # Explicit, ordered shot lists take priority over metaphorical lyrics. With
    # fewer visual directions the current lyric can supply a more specific cue.
    scheduled = groups[index * groups.size / count]
    shots = groups.size == count ? scheduled : locate(cue).first || scheduled || DEFAULT
    shots[index.positive? && index == count - 1 ? -1 : index % (shots.size - 1)]
  end
end
