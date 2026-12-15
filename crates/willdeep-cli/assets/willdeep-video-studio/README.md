# WillDeep 短剧工坊

短剧工坊可以从创意、图片、音乐和视频开始，制作短剧、音乐 MV 和教程视频。短剧支持角色和分集管理，短片支持素材分析、镜头编排与本地合成。

插件的 MCP 服务是唯一的产品 API：WillDeep 主 Agent、Claude Code、Codex 或任何 MCP 客户端都用同一套工具驱动整条流水线，harness 不需要为短剧新增任何工具，只带 `skills/video-studio/SKILL.md` 和一条 MCP 配置。架构见 [ARCHITECTURE.md](ARCHITECTURE.md)，在 WillDeep 之外运行见 [docs/standalone.md](docs/standalone.md)，资产与参考包的设计见 [docs/design/asset-continuity-system.md](docs/design/asset-continuity-system.md)。

## MV 与教程视频

### 导演方案与经验库

把给谁看、第一镜做什么、角色造型、场景、节奏和结尾写成可核对的要求。可以留空让 AI 策划建议，也可以先填好。打开「导演方案与经验库」保存一套，下一条片可再次选用。品牌和主讲人会一起保存，头像只引用本机素材。每套最多 8 条验收经验，可从审片报告选取后改写为具体要求。保存的方案独立于原片，移除方案不影响已经保存的分镜。

AI 策划和内容审片接收导演要求与经验。补镜、重拍和候选评分只从方案中取角色、场景、镜头风格及相关首尾要求。原有创作要求仍会随补镜、重拍请求发出。角色描述用于约束画面，不能保证跨镜头完全一致。

### 剪辑、版本与工程恢复

- 选定镜头后按秒拆分，拆点两侧各至少半秒。拆分保留总时长，复制分镜文字，第二段视频入点顺延。第二镜起可选直接切换、淡至黑场或淡至白场。过渡使用切点前后已有帧，不移动字幕和音轨。
- 在主音轨、镜头原声、配乐之外，可插入 12 段配音或音效，按毫秒设置成片起点、素材入点、时长和增益。调整分镜后要核对绝对时间。纠错表对字幕和译文逐字匹配，只在审片返修时生效，最多 32 条。请核对原始配音和字幕的一致性。
- 在分镜顶部可以撤销或重做最近 50 次编辑。编辑后填写版本备注并保存，最近项目支持按片名和备注查找。任务台账最多保留 500 条记录，长期留存请下载私有工程。
- 「导入工程 ZIP」接受本插件原样导出的私有工程，最大 2 GiB。导入会校验分镜、源文件和素材引用，另存可编辑版本。恢复后没有原来的付费、审片或发布授权。换机时无法凭工程包证明原始录屏来源，需要重新绑定上传的视频。请勿导入自己重新压缩的文件或对外交付包。
- 解压私有工程，可将 picture.edl 作为 30 fps 非丢帧时间线导入剪辑工具，按文件名链接逐镜 MP4。字幕和转场已合成到每段画面，另从 film.mp4 零点放置混音。要改动图层和混音请用工坊打开原 ZIP。

### 制作流程

在首页点「制作 MV 或教程视频」，或从左侧进入「MV 与教程视频」。默认竖屏 9:16，可切换横屏 16:9 或方形 1:1。旧短剧项目和自动制作任务仍走原流程。

1. 拖入素材，或先写一句创作要求。支持 MP3、WAV、M4A（单个 200 MiB），JPG、PNG、WebP（32 MiB），MP4、MOV、WebM（512 MiB）。每个方案最多选 40 份。导入后会在本机保留副本，删除副本不会删除源文件，但引用该素材的旧分镜需要重新选材。
2. 展开每条素材的「分析素材」，可按需选择画面或声音。确认发送后会在素材下方显示摘要。也可以跳过分析，直接在本机剪辑。
3. 选择类型，填写需求和可选片名。选中音频或带声视频作为主音轨。可在分镜编辑里直接按剧情生成背景音乐。主音轨、镜头原声及背景音乐都未启用时导出静音片。片长留空时跟随主音轨，无主轨时默认 30 秒。
4. 「本地生成分镜」按内容、镜头节奏和关键词生成可编辑的初稿。「AI 生成分镜」把要求和已选素材摘要交给宿主策划模型，适合指定叙事角度或复杂创意。选择「短剧策划」时会把文字和选中素材的理解摘要带入原有策划草稿，继续确认角色和剧集。
5. 在分镜条上选择镜头，换素材、改时长、调整入点、移动和插入镜头。教程镜头可填写重点数字或算式。已配置出图服务时可以按画面描述生成单镜配图。配音服务可把字幕合成为一条旁白，使用前需填写已获授权的音色 ID。生成旁白后，用「按主音轨等比调整」校对总时长，然后核对每镜切点。生成和分析服务可能计费。
6. 点「保存分镜」留存版本，或直接「导出 MP4」。最近项目支持回看分镜和成片，重新打开页面可查看仍在处理的任务。导出采用 1080p、30 fps、H.264，选用任意音轨时含 AAC 音频。每条短片限 3–300 秒、1–80 镜，单镜至少 0.5 秒。音频过长截取开头，过短补静音。视频尾部不足时保持末帧。

### 创作示例

- MV 可输入「用雨夜街景剪一支《归途》MV，副歌加快节奏」。在要求末尾加上「歌词：」并逐行粘贴歌词。音乐切点使用本机检测到的起音，缺少素材的镜头显示动态音乐背景。歌词按段落排布，不提供逐字对唱。
- 操作教程可输入「把录屏做成导出教程。步骤：打开文件，选择导出，核对格式，保存副本。」也可使用已分析的口播转录。
- 讲解生意时可输入「从老板视角拆解头疗店推卡。每单 100 元，为什么办卡的钱还不能全算收入？」。如有完整文案，在要求末尾加上「口播：」并分行填写。没有逐句时间码时按字数估算读屏时间。发布前核对数据、假设和引用。

### 给 MV 找镜头

1. 导入一首歌，选择主音轨并填写画面要求。生成分镜后，进入「在线素材库 → 按分镜找素材」。没有上传画面也能先策划。已放入的画面不参与批量填充。
2. 每次可检查最多 10 组空镜头的关键词。比如「雨夜车窗」可改成 `rain drops car window`。搜索只发送所见关键词和筛选条件。选择视频或图片，可限定来源和横竖方向。来源较少时先试「不限方向」和短英文关键词。
3. 查看缩略图、时长、作者、原页和许可。确认导入后，符合格式、大小及解码要求的文件会进入本地素材库。也可在某个镜头点「为这一镜找素材」单独替换，或只导入不填镜头。MV 下载素材默认居中铺满，关掉「居中裁切，铺满画面」可保留完整构图。
4. 导出前核对每项用途限制，可从「本片素材署名」复制当前使用的来源。显示来源不能代替取得授权。网络结果不可用时可继续导入本地文件。导出只使用本地素材，不会在后台采购、下载或生成素材。

| 来源 | 媒体 | 配置 |
| --- | --- | --- |
| [Pexels](https://www.pexels.com/api/documentation/) | 图片、视频 | 插件设置中的 Pexels API Key |
| [Pixabay](https://pixabay.com/api/docs/) | 图片、视频 | 插件设置中的 Pixabay API Key |
| [Wikimedia Commons](https://commons.wikimedia.org/) | 图片、视频 | 无需密钥，筛选有可识别许可的可用格式 |
| [Openverse](https://openverse.org/) | 图片 | 无需密钥，限定 Flickr 和 Wikimedia 来源 |
| [NASA](https://images.nasa.gov/) | 图片、视频 | 无需密钥，参阅 [NASA 媒体使用说明](https://www.nasa.gov/nasa-brand-center/images-and-media/) |

配置密钥后，重启插件服务并刷新。独立运行可设 `VIDEO_STUDIO_PEXELS_API_KEY` 和 `VIDEO_STUDIO_PIXABAY_API_KEY`。相同搜索响应本地缓存 24 小时，候选标识约两小时有效。授权、地区网络和来源配额可能影响结果。下载到本地的文件独立保留。

### 教程视频与主讲人

「品牌与主讲人」默认不需要填写。品牌名称、品牌口号、主讲人姓名、身份均可独立使用。填写品牌后可另选中部淡水印。所有显示的标识都会合成到成片像素中，无法阻止他人裁切或遮盖。

- 无需本人出镜时直接使用录屏、图片、讲稿或录音。若上传有声视频，可勾选「只取原声，不显示此视频」。
- 头像可选照片、视频静帧或保留原口型的小视频。拖动裁切框，调整放大倍数、直径和四角位置。视频头像从头播放，在切镜时保持原时间线，播完停在末帧。裁切范围固定，录制时尽量保持人脸位置稳定。
- 「使用口播原声」将该视频设为主音轨，「仅作头像」可搭配独立录音。录制视频和原声可以完全在本机完成合成。
- 「用音频生成口型」默认关闭。只有确认肖像、声音授权及外发后才发送缩放后的完整画面和主音轨。圆形裁切仅用于本地合成。此操作在导出前生成独立视频，不做直播推流。检查口型后再导出。

口型服务可选已有的 H3 兼容视频服务（`ref2va`，首帧和声音，最长 15 秒，效果视模型而定）或自部署服务（`multipart`，最长 300 秒）。后者接收 HTTP POST，正文为 `multipart/form-data`，字段为 `image`（JPEG）或 `video`（无声 MP4）、`audio`（16 kHz 单声道 WAV）及可选 `model`。配置密钥时带 Bearer 鉴权。响应为 MP4 文件，最多 256 MiB。独立运行使用 `VIDEO_STUDIO_LIPSYNC_PROVIDER`、`VIDEO_STUDIO_LIPSYNC_API_BASE`、`VIDEO_STUDIO_LIPSYNC_API_KEY`、`VIDEO_STUDIO_LIPSYNC_MODEL`。自部署地址需包含完整路径。

### 素材理解接口

在 WillDeep 插件中心打开「短剧工坊」的设置。图片理解与音频理解分别填写地址、密钥和模型 ID。密钥使用宿主 secret 字段，不在工作台回显。保存后回到工作台刷新。配置状态只表明字段已填好，未主动调用模型。

| 接口 | 输入 | OpenAI 兼容路径 |
| --- | --- | --- |
| 图片理解 | 图片或视频抽样，最多 5 帧，最长边 1024 像素 | `/v1/chat/completions` 的 `image_url` |
| 音频理解 · 听音 | 音乐、人声或视频音轨的前 120 秒 | `/v1/chat/completions` 的 `input_audio` |
| 音频理解 · 转录 | 前 600 秒的单声道语音，保存转录文字 | `/v1/audio/transcriptions` |

图片理解和听音请求可附带前 2000 字创作要求。视频只分析抽样画面及所选音轨，无法保证覆盖瞬间事件。地址可包含 `/v1`，仅接受 HTTPS 或本机回环 HTTP。独立 MCP 进程可用 `VIDEO_STUDIO_VISION_API_BASE`、`VIDEO_STUDIO_VISION_API_KEY`、`VIDEO_STUDIO_VISION_MODEL` 及同后缀的 `VIDEO_STUDIO_AUDIO_UNDERSTANDING_*`。后者的 `MODE` 支持 `chat` 或 `transcriptions`。

本机需要 FFmpeg 和 ffprobe。macOS 使用系统 AppKit 渲染中文，Linux 需另装 ImageMagick 和 Noto CJK 字体。短片任务和素材元数据保存到插件数据目录的 `studio/` 子目录。输出与视频任务使用同一成片目录，默认在 `~/Movies/WillDeep Video Studio`。本机剪辑无需填写视频生成 API 密钥。

## 短剧能力

- 资产库：造型、场景与场景变体、道具、声音独立建档、出图、选定、归档与审核；声音资产须确认授权才能生成。
- 镜头参考包：每一镜绑定场景、出场角色（造型、声音、主次、站位、换装说明）与道具；服务端按用途与 Provider 能力编译成有顺序的参考，超限不静默截断，提交视频时写入参考快照。
- 配音与导出：`voice.generate` 给台词配音并记时长与台词指纹；`drama.export_manifest` 输出按集按镜的交接清单。

- 短剧项目：首页按剧名管理；AI 策划只在用户确认 `short_drama_plan` 卡片后落库。
- 引用技能：策划对话框输入 `$` 列出并引用 WillDeep 已启用的技能（含插件自带的）。页面只递技能 identifier，SKILL.md 正文与磁盘路径都不出宿主；一次最多引用 3 个。
- 角色与剧本：角色定妆独立于分镜帧；分集可切换，剧本、分镜剧情和逐句台词都可编辑。
- 图片候选：宿主通过 some.im 调用用户选择的 `gpt-image-2` 或 `nano-banana-2`，支持一次生成多张角色定妆、首帧和尾帧候选；密钥不出宿主。
- 文生视频：不提供参考图时提交 `t2va`。
- 首帧图生视频：提供本地 PNG、JPEG 或 WebP 时提交 `fl2va` 与 `input_reference`。
- AI 导演：读取 WillDeep 已启用的聊天 Provider 和模型；默认沿用当前 Provider 的 Flash 档，也可在页面中固定 Provider/模型。
- 异步任务：保存本地 ID 与远端任务 ID，区分草稿、提交、排队、生成、完成和失败。生成队列页在有活动任务且窗口可见时每 8 秒问一次上游，任务全部跑完就停；开关在页头，关掉后只在手动刷新时问。
- 成品管理：完成后默认流式下载 MP4，也支持关闭自动下载后手动下载或重试下载；可在访达中定位，移除任务记录不会删除视频文件。
- 就地播放：队列页直接播放已下载的成片，默认显示首帧，支持拖进度、调音量和放大播放。成片本身仍留在用户的输出目录，只在插件媒体目录里做一个硬链接给页面加载（见「数据与安全边界」）。
- 聊天接力：选中聊天文本执行“发送到视频工坊”，先保存为可编辑草稿，不会直接产生费用。

## 安装与配置

1. 运行 `ruby scripts/package.rb`，在 WillDeep 插件中心选择生成的 `build/willdeep-video-studio-0.60.0-rc1.zip`。安装包只包含运行文件，不含前端开发依赖和设计稿。
2. 审核插件声明的进程、网络、凭据、AI 聊天、图片生成、Provider 读取和技能读取权限后安装。
3. 如需调用视频生成，在插件设置中填写 `Video API Key`。该字段为 `secret`，由宿主安全存储，不写入任务文件或页面。
4. 默认 API Base 为 `https://hub.tsingfly.com`，默认视频模型为 `MiniMax-H3`，默认输出目录为 `~/Movies/WillDeep Video Studio`。

聊天模型和 some.im 图片模型的密钥都由 WillDeep 宿主管理。插件页面只选择允许的 Provider ID 与模型名，不接触凭据。

## Provider 抽象

页面和任务存储只依赖统一的异步生命周期：

1. `create(request)` 返回远端任务 ID、状态和可选输出地址；
2. `retrieve(remoteID)` 返回标准状态 `queued / in_progress / completed / failed`；
3. `download(url, remoteID)` 把成品流式保存到本地。

默认 `OpenAIVideosAsyncAdapter` 对接 Tsingfly Hub 的 MiniMax-H3：以 multipart 请求 `POST /v1/videos`，通过 `GET /v1/videos/{id}` 查询。任务由 `extra_params.task` 决定：`t2va` 文生、`fl2va` 首帧图生（`input_reference`）、`ref2va` 全参考（1~3 段参考视频走 `input_references`，或首帧加对白音轨走 `input_reference` 加 `audio_reference`）。FPS 固定 24，时长 4~15 秒，`flow_shift=12` 与 `audio_flow_shift=3` 成对。提示词由服务端按 H3 的三段式 / 六段式渲染。后续接入其他视频服务时，只需实现同一适配器边界，不必改 React 页面或任务仓库。

创建请求若发生网络超时、返回非法 JSON 或缺少任务 ID，任务会标记为“提交结果不明确”，插件不会自动重新 POST。MCP 重启后也会恢复中断的提交为不明确状态。用户核对服务端后才能经页面确认显式重试。查询阶段的 429 会保留任务及 `Retry-After` 并退避，既不误判生成失败，也不重叠堆积轮询请求。

## 本地开发

前端使用 Yarn：

```bash
cd ui
yarn install
yarn test
yarn build
```

服务端测试使用本地假网关，不访问真实服务，并可生成 Markdown 与 JSON 报告（CI 逐个执行 `scripts/*_test.rb`）：

```bash
ruby scripts/server_test.rb build/ci/server_report.md build/ci/server_report.json
```

```bash
ruby scripts/standalone_pipeline_test.rb build/ci/standalone_report.md build/ci/standalone_report.json
```

`standalone_pipeline_test.rb` 不带任何 WillDeep 扩展、只靠环境变量直连的假网关，从策划一路跑到导出清单，是「harness 不加工具」这条原则的验收。

插件提交中包含 `ui/dist`，安装器无需现场安装依赖或运行构建。

## 数据与安全边界

- 数据都落在宿主按 pluginID 分的同一个目录 `~/Library/Application Support/WillDeep/plugin-data/willdeep-video-studio/`（独立运行用 `VIDEO_STUDIO_DATA_DIR` 指定）：任务 `jobs.json`（最多 500 条）、短剧 `dramas.json`（最多 100 部，含资产与参考包）、历史 `history/`、生成的图片与音频 `generated-images/`。旧版本的 `plugin-data/video-studio/jobs.json` 会在首次启动时复制过来，原文件保留不删。在 willdeep-rs 的 Web 宿主里，用到的媒体还会在 `~/.willdeep/plugin-media/willdeep-video-studio/` 里出现一份硬链接（即宿主下发媒体用的目录）。
- 候选图与音频只记文件名，绝对路径与页面 URL 在读出时按媒体目录派生；旧存档里的绝对路径照常认。
- 出图、配音的直连密钥只通过环境变量进入 MCP 进程（`VIDEO_STUDIO_IMAGE_API_KEY`、`VIDEO_STUDIO_TTS_API_KEY`），不写入任何存档，工具结果也不返回。WillDeep 内出图优先借宿主凭据；宿主宣告 `willdeep/audio/synthesize` 时配音也优先由宿主代管，不另配 key。
- 存档读不出来时插件拒绝写入并原样保留文件，不会按空档覆盖。遇到 `-32002` 错误请先去看那个 JSON 文件。
- 模型递上来的图片路径必须落在 `generated-images/` 内，符号链接一律拒绝。
- API Key 只通过插件 secret 设置注入 MCP 进程，状态接口和持久化文件均不返回它。
- API Base 只接受 HTTPS；仅测试时允许 localhost HTTP。
- 参考图限制为 PNG/JPEG/WebP 且不超过 32 MiB；单个视频下载上限 1 GiB。
- 输出下载地址必须使用 HTTPS；本地集成测试只放行 localhost HTTP。
- 插件不会创建后台定时任务。轮询只发生在页面打开、停在生成队列页、窗口可见且确实有活动任务时；任务跑完轮询自己停，用户也可以直接关掉。
- 页面播放成片走宿主放行的本地媒体入口：macOS 宿主是 `willdeep-plugin://bundle/__media__/`（指向插件数据目录下的 `generated-images/`），willdeep-rs 的 Web 宿主是同源的 `/plugin-media/willdeep-video-studio/`（指向 `~/.willdeep/plugin-media/willdeep-video-studio/`，插件按需硬链接过去，跨卷退化为拷贝）。插件在 `generated-images/` 里为成片建一个同名硬链接并抽一张首帧 PNG，成片原件保留在用户的输出目录。默认不上传，按下面的 OSS 设置交付。
- 服务端按 MCP `initialize` 的 `clientInfo.name` 认宿主（willdeep-rs 发 `willdeep`），据此决定媒体根、页面 URL 前缀和递给宿主的绝对路径；认不出来时按 macOS 宿主的老行为。`VIDEO_STUDIO_HOST_MODE=web|desktop`、`VIDEO_STUDIO_HOST_MEDIA_ROOT` 可手动覆盖。

### 按剧情编曲

在「分镜编辑 → 本地配乐与混音」选风格，检查时间轴各镜的配乐段落，点击「按剧情编曲」。试听后可以换一版，或单独调整一个镜头的情绪再生成。普通配乐仍保留统一编排。剪辑变化后按页面提示重新编曲，原音轨仍保留在素材库。

AI 分镜在同一次回复里为每镜给出一个 `musicCue`。本地分镜或未标记的镜头按剧情与对白推断。主旋律、和声、鼓点和尾音由本机生成，剪辑时间精确到毫秒。共享节拍贯穿全片，旁白段减少音符密度，鼓点可以在小节中途进入。音轨合成后再与对白和原声混音。

| 分镜标记 | 本机处理 |
| --- | --- |
| `suspense` | 低频双拍、稀疏旋律 |
| `narration` | 降低伴奏、减半节奏密度，为人声留出空间 |
| `steady` | 保持所选风格的常规编排 |
| `build` | 鼓点逐渐加密，向下一处剪辑点推进 |
| `impact` | 在转折处加入低鼓和镲，再保持律动 |
| `resolve` | 停下鼓组，回到主和弦，拨弦收束 |

例如将下面的数据传给 `studio.score`。剪辑起点从 0 开始，按每镜时长累加，不能使用素材源入点。每段至少 100 毫秒，最多 80 段，最后一段持续至片尾。保留相同参数即可复现。工程 ZIP 的 `storyboard.json` 包含音轨生成参数及各镜标记。

```json
{
  "preset": "cinematic", "bpm": 96, "seed": 23, "durationSec": 28,
  "cues": [
    {"startMs": 0, "role": "suspense"},
    {"startMs": 5200, "role": "narration"},
    {"startMs": 11600, "role": "steady"},
    {"startMs": 14400, "role": "build"},
    {"startMs": 17350, "role": "impact"},
    {"startMs": 22100, "role": "resolve"}
  ]
}
```

短剧在「分集成片 → 背景音乐」选择「本地剧情配乐」，可以在逐镜清单覆盖情绪。调用 `episode.save_compose_settings` 时设置 `settings.bgm` 为 `{"source":"local","preset":"cinematic","seed":23,"shotCues":{"实际镜头ID":"impact"}}`。随后给 `episode.generate_music` 或 `episode.compose` 传入 `expectedSource: "local"`，防止其他窗口切换来源。手动合成按实际剪辑时长编曲，自动制作按锁定分镜编曲并保留独立的听音验收。本机编曲不请求音乐模型，自动制作的策划、语音、视频及审核仍需相应服务和授权。已明确选择的导入音乐与可选 ACE-Step 模式仍可使用。

### 本地配乐与混音

在 MV 或教程的分镜编辑区选择「本地配乐」，按片长生成 3 至 300 秒的 WAV。无需云端密钥、采样包或 Node.js，速度可选 70 至 160 BPM。「换一版」会改编同风格的乐句，保留先前的素材。记下风格、BPM 和版本号可以重新生成相同的编排。

| 风格 | preset | 默认 BPM | 编排 |
| --- | --- | ---: | --- |
| 教程同款 | tutorial | 120 | 和弦铺底、拨弦、低音与电子鼓 |
| 舒缓 | calm | 84 | 稀疏拨弦与柔和低音 |
| 动感 | pulse | 132 | 四拍底鼓与切分低音 |
| 爵士摇摆 | jazz | 108 | 摇摆节奏、电钢琴和行走低音 |
| Lo-fi | lofi | 78 | 音高轻微浮动的琴音与后置鼓点 |
| 国风 | guofeng | 92 | 五声音阶与滑音拨弦 |
| 悬疑 | suspense | 88 | 半音张力与低频脉冲 |
| 电影感 | cinematic | 96 | 合成弦乐渐强与回声 |

调用 studio.score 并传入 `{"preset":"tutorial","bpm":120,"seed":0,"durationSec":24}` 可复现示例教程的原始编排。用 studio.status 取 asset，把其 id 加入 plan.assetIds 并设为 musicId。主音轨 audioId 保持不变。musicGainDb、sourceGainDb 分别调节配乐与镜头原声，keepSourceAudio 可按各镜入点保留原声。duckMusic 默认开启，主音轨响起时压低配乐，无主音轨时使用镜头原声控制。配乐不足会循环。

字幕和口播按成片时间轴编辑。可导入 SRT，或在字幕数组 subtitles 填写 `{"startMs":100,"endMs":2100,"text":"欢迎","translation":"Welcome"}`。译文可选。主音轨已授权转录且带时间戳时，策划会尝试导入匹配的时间轴，缺少时间戳时按镜头文案分配。显式传空数组保留分镜字幕。

### 补镜、恢复和交付

- studio.fill 要求 plan、稳定的 requestID、confirmExternal、confirmPaid 和 maxVideos。默认仅补空镜。shotNumbers 从 1 开始，显式指定可替换已有镜头。candidates 为 1 至 3，maxVideos 须等于镜头数乘以候选数。单镜至多 15 秒。先检查全部请求，再购买。默认依据解码、黑屏、冻结、画幅及分辨率择优。单独授权图片理解服务后，按画面匹配度 50%、连续性 30%、构图 20% 排序，技术指标用于同分取舍。每个通过技术检查的候选最多发一次抽帧请求，无有效评分的片段可手选。内容排名不能代替成片审查。
- 正式成片可指定 plan.visualRequirement。auto 使用明确的画面要求，cards 允许图文卡片，media 要求每镜有图片或视频，video 要求每镜有视频，recording 要求每镜绑定用户上传的视频。上传来源不能证明素材内容真实，旧工程若缺来源记录可重新导入。
- 在最近项目中选「继续」，或对 job.resumable 为真的任务调用 studio.resume 并传 jobID。原任务号、费用和已完成的审片批次会保留。相同请求重复调用请复用 requestID。不要为同一个待核账请求另起任务。模型请求中途断开时按已消耗预算计算，继续时可能要再次调用未取得结果的批次。
- studio.render 不带 review 时仅在本地预览。通过审片后，deliveryPath 是面向分享的 ZIP，只含定稿、封面及适用的 SRT、VTT。archivePath 是私有工程包，包含原始音视频全文件、分镜、透明文字层和审片记录。即使仅引用了几秒，也请勿将私有包直接公开。可从审片版本或私有工程 ZIP 恢复分镜。
- 整剧交付 ZIP 仅收录验收通过的分集 MP4。OSS 上传失败保留本地定稿。在短片详情重试上传或调用 studio.publish 并传 jobID 和 confirm=true，服务会重新校验定稿摘要，重传不会触发生成。整剧使用 production.publish。

### 云服务

在插件设置中选择服务，更新后重启插件。独立运行的环境变量对应关系见 mcp.json。

- 视频任务 video.generate 使用 wan 或 seedance 时单独填写对应密钥。Wan 默认 wan3.0-video，按工作空间填写 https://工作空间ID.cn-beijing.maas.aliyuncs.com 等实际地址。Seedance 默认 doubao-seedance-2-0-260128，可配置模型或接入点 ID。当前适配文生视频和首帧图生视频，720p、4–15 秒。先用 dryRun 查看请求。等待已提交任务结束再切换服务。
- 清飞视频选择 tsingfly 并填写视频密钥。MV 和教程的清飞图片、配音只需填写清飞图片与配音密钥，使用 Qwen-Image-2.1 和 Qwen3-TTS-12Hz-1.7B-CustomVoice，音色可填 uncle_fu 或 vivian。可与其他视频服务同时使用。
- OSS 默认关闭。填写地域、Bucket、前缀、AccessKey ID 和 Secret，可选 STS token 与 CDN 域名。建议专用 RAM 凭证仅允许指定前缀的 PutObject。选择仅 MP4 或 MP4 + ZIP 后，MV 和教程按所选审片模式通过后上传。独立 video.generate 下载完成后默认会按配置上传 MP4，需审片时务必在创建任务时传 deferUpload=true。链接不带签名，不修改 ACL，私有桶需自行配置访问。使用单次 PUT，不支持分片续传。

### 自主审片与返修（0.57）

MV 与教程在分镜底部选择「成片审查与返修」。也能在空项目只选择一个视频素材直接审片。后台任务可从最近项目重新打开，关闭宿主或休眠可能中断，通宵模式可填写截止时间并单独开启自动恢复。短暂断网时最多等待 15、45、120 秒分别重试，保留已完成批次和原预算。插件进程意外中断后，在宿主再次发送 MCP 初始化完成通知时尝试接管原任务，最多三次。到期、取消、配置变更时停止，不会唤醒已关机的电脑。单条审片支持 0.25–300 秒。已启动的外部调用不能撤销。

| 模式 | 最多返修 | 核验范围 |
| --- | ---: | --- |
| 快速导出 | 0 | 仅本地预览，不上传 |
| 本地技术检查 | 2 | 解码、黑屏、静止、持续静音、峰值、字幕阅读密度和可用素材长度 |
| 标准 | 2 | 增加每秒 2 帧的拼图审查、1 处局部密集抽帧、分段听音或转录、逐项验收 |
| 精细 | 5 | 最多复查 4 处 |
| 导演 | 10 | 最多复查 10 处，逐镜在字幕中点再做文字识别和遮挡检查 |
| 通宵 | 20 | 最多复查 24 处，逐镜核对字幕，可指定结束时间 |

图片理解和音频理解沿用插件设置。转录模式只能检查转录文字，无法据此确认混音或口型。音轨按 60 秒分段；可填写原稿辅助逐句检查。独立终审可选择将分镜、需求与审片证据交给宿主模型，默认使用图片理解服务的新会话。模型检查是抽样，报告列出覆盖、检查依据、未通过项和各版 SHA-256。检查未完成或必须解决的问题未清零时保留本地文件并暂停自动上传。本地模式的通过只代表技术检查通过。

自动修复包括调早素材入点、调整主音轨增益、从裁切恢复完整构图。付费重拍默认关闭，单独开启后可用文字生成替换不超过 15 秒的分镜，保留时间轴与主音轨，不保证复刻原画面。最多 40 份素材。重拍不自动发送原片或人物参考。审片可按指定纠错表替换字幕、移动时间轴字幕、压低遮盖对白的配乐和柔化突兀切镜。旁白和音乐内容不自动重写。保护已满足的验收项，优先选择未通过项较少的版本，同等结果保留旧版。连续两轮没有改进时停止。支持点击时间定位，下载任意版本的 MP4；ZIP 为保留版本的工程，附 review.json。

审片调用上限、付费重拍上限和时间独立生效。金额预算按填写的单价估算，不能代替供应商硬限额。下一次调用前预扣，预算不足就停止，不自动重试状态不明的付费操作。每次视频生成算一次重拍，查询进度不算重拍。不能中途打断已在运行的外部请求。版本、抽帧、报告和原素材存储在本地，可能包含敏感信息。开启 ZIP 上传只发布单独制作的交付包。

MCP 调用示例（将 plan 设为 studio.plan 已返回的可编辑对象）：

- studio.render 可传 review 对象。不传时只在本地预览。本地检查传 `{"mode":"local"}`。授权后可用 `{"mode":"director","confirmExternal":true,"maxRounds":4,"maxCalls":40,"requirements":["结尾展示扫码配对成功"],"maxRetakes":0}`。
- 普通视频可用 video.generate 设置 deferUpload=true，再把任务 id 作为 videoID 交给 studio.review。支持等待生成完成，单个远端任务每次最多等待一小时，遇临时故障可续查。原文生视频可以单独授权整段文生重拍。已有 renderID 或 assetId 可复查，但不触发上传。
- studio.inspect 接收 renderID（可选 version）、videoID 或 assetId 三者之一，支持 firstMs、lastMs、frameCount、audio、sheets。区间抽帧及 WAV 最长 60 秒，一次最多 24 帧；拼图与技术检查针对全片。所有任务以 studio.status 查询，studio.cancel 协作取消。
