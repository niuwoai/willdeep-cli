# 内置 schema：哪些节/键是可以被页面编辑的、类型与显示名是什么。
#
# 只收录 ~/.willdeep/config.toml 里真实存在的键。文件里出现而 schema 没有的键一律算
# unknownKeys，页面只读展示、不改不删，避免这个插件猜错了键名就把用户配置搞坏。
#
# default 只在宿主已明确约定默认值时提供，其余为 nil，页面显示未设置。
require "ipaddr"

module ConfigSchema
  TYPES = %w[string int float bool stringArray secret enum].freeze

  SECRET_NEVER_REVEAL = "仅供插件页面显示已保存的密钥，Agent 不要调用"

  # 与 willdeep-cli 的 CONFIG_VERSION 同一口径：解析器只认这一个值，
  # 写别的整数会让 `config check` 和配置加载直接失败。
  KNOWN_CONFIG_VERSION = 1

  ROOT = "".freeze

  # 下面三组取值以 willdeep-rs 的解析器为准（approval.rs `ApprovalMode::parse`、
  # main.rs `parse_provider` / `parse_api`）：写进别的值，rs 启动时直接报错。
  # WillDeep mac 只读 [agent] 的路由开关与 [notifications]，不解析这三个键。
  APPROVAL_MODES = [
    { id: "read-only", label: "只读" },
    { id: "strict", label: "严格：每次都问" },
    { id: "smart", label: "智能：危险操作才问（推荐）" },
    { id: "workspace-write", label: "工作区内放行" },
    { id: "full-access", label: "完全放行" }
  ].freeze

  EXTERNAL_MODEL_ERROR = "名称须为 1 到 256 字节，不能以 - 开头，不能包含控制字符或首尾空白。".freeze

  EXTERNAL_POLICIES = {
    "off" => "禁止使用", "ask" => "仅按本次明确指令", "auto" => "允许主模型自动派工"
  }.freeze

  PROVIDER_KINDS = [
    { id: "auto", label: "自动识别" },
    { id: "some-im", label: "some.im" },
    { id: "openai-compatible", label: "OpenAI 兼容" },
    { id: "anthropic", label: "Anthropic" }
  ].freeze

  API_DIALECTS = [
    { id: "auto", label: "自动" },
    { id: "chat-completions", label: "Chat Completions" },
    { id: "responses", label: "Responses" },
    { id: "anthropic-messages", label: "Anthropic Messages" }
  ].freeze

  UI_MODES = [
    { id: "full", label: "完全 UI" },
    { id: "compact", label: "简洁 UI" }
  ].freeze

  INPUT_SUGGESTION_COLORS = %w[reset black red green yellow blue magenta cyan gray dark_gray light_red light_green light_yellow light_blue light_magenta light_cyan white].map do |id|
    { id: id, label: id.tr("_", " ") }
  end.freeze

  # 与 willdeep-core 的 SELECTABLE_CONTEXT_WINDOWS 同一口径：1M 是 2^20，不是 1_000_000。
  # 配置页点一下填入的数，必须是解析器能存下的那个数。
  TOKEN_PRESETS = [
    { label: "32K", value: 32_768 },
    { label: "64K", value: 65_536 },
    { label: "96K", value: 98_304 },
    { label: "128K", value: 131_072 },
    { label: "192K", value: 196_608 },
    { label: "256K", value: 262_144 },
    { label: "384K", value: 393_216 },
    { label: "1M", value: 1_048_576 }
  ].freeze

  def self.labels_of(list)
    list.each_with_object({}) { |m, h| h[m[:id]] = m[:label] }
  end

  # 静态节：名字固定
  STATIC_GROUPS = [
    {
      id: "root", section: ROOT, title: "常规", description: "全局默认值",
      fields: [
        { key: "version", label: "配置版本", type: "int", default: nil,
          options: [KNOWN_CONFIG_VERSION], optionLabels: { KNOWN_CONFIG_VERSION => KNOWN_CONFIG_VERSION.to_s },
          description: "配置文件格式版本，运行时只认 1；写别的值会让整份配置加载失败，不写按 1 处理" },
        { key: "default_provider", label: "默认提供商", type: "string", default: nil, ref: "providers",
          description: "对应 [providers.<id>] 里的 id" },
        { key: "default_model", label: "默认模型", type: "string", default: nil, virtual: true,
          description: "默认提供商实际使用的模型，写回 [providers.<默认提供商>] 的 model" }
      ]
    },
    {
      id: "ui", section: "ui", title: "终端 UI", description: "Rust 终端界面偏好；保存后重新打开客户端生效",
      fields: [
        { key: "mode", label: "UI 模式", type: "enum", default: "full",
          options: UI_MODES.map { |m| m[:id] }, optionLabels: labels_of(UI_MODES),
          description: "默认完全 UI；简洁 UI 固定隐藏正文与输入边框、活动区和权限标签，不随闲置、按键或点击自动切换" },
        { key: "attachment_shortcut", label: "附件管理快捷键", type: "enum", default: "Ctrl+K",
          options: %w[Ctrl+K Alt+K F3],
          description: "打开草稿附件。F3 始终可用。在 Mac 上使用 Alt+K 时，终端需将 Option 键设为 Meta。" },
        { key: "compact_status_line", label: "简洁 UI 显示底部信息行", type: "bool", default: true,
          description: "在最下面一行显示就绪、焦点、上下文、Token、缓存、用时与快捷键；只影响简洁 UI" },
        { key: "check_updates", label: "后台检查 CLI 新版本", type: "bool", default: true,
          description: "后台低频查询公开版本，空闲时每个版本只提醒一次；不自动安装或打断任务" },
        { key: "input_suggestion_color", label: "输入建议颜色", type: "enum", default: "gray",
          options: INPUT_SUGGESTION_COLORS.map { |m| m[:id] }, optionLabels: labels_of(INPUT_SUGGESTION_COLORS),
          description: "模型给出的输入建议文字颜色；支持终端 16 色名称" },
        { key: "copy_on_select", label: "拖选后自动复制", type: "bool", default: true,
          description: "在聊天区拖选文字，松手就写进剪贴板；关掉之后仍可用 Ctrl+C 或 y 手动复制。只想看不想覆盖剪贴板时关掉它" },
        { key: "show_tips", label: "显示使用技巧引导", type: "bool", default: true,
          description: "在 TUI 中以单行间歇方式轮换提示 !、$、@、/ 等快捷用法；关闭后不再显示" },
        { key: "input_suggestion_italic", label: "输入建议斜体", type: "bool", default: false },
        { key: "input_suggestion_underline", label: "输入建议下划线", type: "bool", default: false }
      ]
    },
    {
      id: "agent", section: "agent", title: "Agent 行为", description: "回合上限、审批与派发策略",
      fields: [
        { key: "max_turns", label: "最大回合数", type: "int", default: nil, min: 1, max: 1000,
          description: "1 到 1000；不写时用内置默认" },
        { key: "approval", label: "审批策略", type: "enum", default: nil,
          options: APPROVAL_MODES.map { |m| m[:id] }, optionLabels: labels_of(APPROVAL_MODES),
          description: "写文件、跑命令、联网前要不要先问你" },
        { key: "small_model_routing", label: "小模型路由", type: "bool", default: nil,
          description: "把轻量任务交给小模型" },
        { key: "auto_dispatch_read_only", label: "只读操作自动派发", type: "bool", default: nil },
        { key: "max_deep_calls_per_harness", label: "单次会话最大深度调用", type: "int", default: nil,
          min: 0, max: 16, description: "0 到 16" },
        { key: "compressor_model", label: "压缩模型", type: "string", default: nil,
          description: "上下文压缩用的模型；some.im 默认走网关托管压缩，其它提供商默认取会话模型" },
        { key: "compressor_profile", label: "压缩提供商档案", type: "string", default: nil, ref: "providers",
          description: "把上下文压缩整套换到这个档案的端点、密钥与模型，主模型不变" },
        { key: "compressor_context_window", label: "压缩上下文窗口", type: "int", default: nil, min: 4000, max: 1_048_576, presets: TOKEN_PRESETS,
          description: "摘要器一次能吃下的原料上限；不写取压缩档案的 context_window，再没有就沿用会话窗口" },
        { key: "compressor_candidate_timeout_seconds", label: "单段压缩等待（秒）", type: "int", default: nil, min: 15, max: 600,
          description: "每个候选模型一次摘要请求最多等这么久；不写是 60 秒。慢推理模型做兜底时调大" },
        { key: "compressor_timeout_seconds", label: "整次压缩预算（秒）", type: "int", default: nil, min: 15, max: 3_600,
          description: "一次压缩全部分块、合并和二次压缩共用的时间；不写时按实际分块数计算，写了不能短于单段等待" }
      ]
    },
    {
      id: "external_agents", section: "external_agents", title: "外部子代理",
      description: "WillDeep 全局配置（无需按会话单独配置）：内置支持 Claude Code、Codex 与 Antigravity（agy）。派工会把任务和选定内容交给本机安装的对应 CLI。禁止使用时，即使点名也不会派工；其余模式下，本次指令中的禁止要求优先。保存后在新会话生效。",
      fields: [
        { key: "claude", label: "Claude Code（claude）", type: "enum", default: "ask",
          options: EXTERNAL_POLICIES.keys, optionLabels: EXTERNAL_POLICIES,
          description: "默认仅在你明确要求时使用，例如「用 Claude Code 帮我审查代码」。选择自动派工后可由主模型自动调用。" },
        { key: "claude_model", label: "Claude Code 模型", type: "string", default: nil, format: "external_model",
          description: "可选，留空使用 Claude Code CLI 的默认模型。" },
        { key: "codex", label: "Codex", type: "enum", default: "ask",
          options: EXTERNAL_POLICIES.keys, optionLabels: EXTERNAL_POLICIES,
          description: "默认仅在你明确要求时使用，例如「这次允许用 Codex 审查代码」。" },
        { key: "codex_model", label: "Codex 模型", type: "string", default: nil, format: "external_model",
          description: "可选，留空使用 Codex CLI 的默认模型。" },
        { key: "agy", label: "Antigravity（agy）", type: "enum", default: "ask",
          options: EXTERNAL_POLICIES.keys, optionLabels: EXTERNAL_POLICIES,
          description: "选择自动派工后，仍可在本次指令中指定「这次不要用 agy」。" },
        { key: "agy_model", label: "agy 模型", type: "string", default: nil, format: "external_model",
          description: "可选，留空使用 agy CLI 的默认模型。" }
      ]
    },
    {
      id: "local_model", section: "local_model", title: "本地模型", description: "本地推理服务的接入方式",
      fields: [
        { key: "enabled", label: "启用本地模型", type: "bool", default: nil },
        { key: "base_url", label: "服务地址", type: "string", default: nil },
        { key: "summary_model", label: "摘要模型", type: "string", default: nil },
        { key: "prefer_for_titles", label: "标题优先生成", type: "bool", default: nil },
        { key: "prefer_for_context_summaries", label: "上下文摘要优先", type: "bool", default: nil },
        { key: "prefer_for_worker_routing", label: "Worker 路由优先", type: "bool", default: nil }
      ]
    },
    {
      id: "skills", section: "skills", title: "技能", description: "额外的技能搜索目录。已安装的技能在下方列出，不写在这里。",
      fields: [
        { key: "roots", label: "额外搜索目录", type: "stringArray", default: [],
          description: "一行一个目录，用来补充用户技能目录之外的共享技能库" }
      ]
    },
    {
      id: "rules", section: "rules", title: "规则", description: "每轮都生效的全局规则，按顺序拼接进提示词。",
      fields: [
        { key: "files", label: "规则文件", type: "stringArray", default: [],
          description: "一行一个文件或目录；目录里的 Markdown 按文件名排序拼接，排在后面的更具体" }
      ]
    },
    {
      id: "notifications", section: "notifications", title: "通知", description: "提示音与 Webhook 通知",
      fields: [
        { key: "sound", label: "提示音", type: "string", default: nil },
        { key: "custom_sound_file", label: "自定义音频文件", type: "string", default: nil },
        { key: "custom_sound_display_name", label: "自定义音频名称", type: "string", default: nil },
        { key: "webhook_enabled", label: "启用 Webhook", type: "bool", default: nil },
        { key: "webhook_url", label: "Webhook 地址", type: "string", default: "" },
        { key: "webhook_on_task_completed", label: "任务完成时通知", type: "bool", default: nil },
        { key: "webhook_on_attention_required", label: "需要关注时通知", type: "bool", default: nil }
      ]
    },
    {
      id: "web", section: "web", title: "Web App",
      description: "内嵌 Web UI 的默认监听；未显式指定 --listen / /webapp 地址时使用。已启用的 Runtime Web 服务地址优先于本项。",
      fields: [
        { key: "listen", label: "监听地址", type: "string", default: "127.0.0.1:9847", format: "socket_addr",
          description: "必须是 IP:PORT（如 127.0.0.1:9847、[::1]:9847），不能写 localhost。Runtime /webapp 只接受回环；willdeep --web 可用非回环。" }
      ]
    },
    {
      id: "intake", section: "intake", title: "公网入口",
      description: "站点、表单与 webhook 的对外监听。站点、表单与 webhook 列表在 Web 的「公网入口」页维护。",
      fields: [
        { key: "enabled", label: "启用公网入口", type: "bool", default: false,
          description: "开启后按监听地址提供站点、表单和 webhook；实例联邦已启用时不能关，否则整份配置加载失败" },
        { key: "listen", label: "监听地址", type: "string", default: "127.0.0.1:9857", format: "socket_addr",
          description: "必须是 IP:PORT（如 127.0.0.1:9857、[::1]:9857），不能写 localhost；前面用反向代理按域名转发到这个端口" },
        { key: "public_url", label: "访客访问地址", type: "string", default: "", format: "intake_origin",
          description: "访客实际打开的 http(s) origin，如 https://intake.example.com；不能带路径、查询、片段或账号密码，留空时按监听地址拼" },
        { key: "cloudflare_tunnel", label: "启用 Cloudflare 命名隧道", type: "bool", default: false,
          description: "公网入口开启时生效。将 Cloudflare 控制台的公开主机名指向固定端口的回环监听，并填入 HTTPS 访客地址" },
        { key: "cloudflare_tunnel_token", label: "Cloudflare 隧道令牌", type: "secret", default: nil, secret: true,
          description: "可在 Web 的公网入口页保存并立即应用。未在配置中填写时使用 Runtime 的 TUNNEL_TOKEN 环境变量" }
      ]
    }
  ].freeze

  # 集合：节名是 <prefix>.<实例名>，实例名由用户决定，字段模板固定
  COLLECTION_GROUPS = [
    {
      id: "providers", prefix: "providers", title: "模型提供商",
      description: "每个 [providers.<id>] 是一个提供商", instanceHint: "id 用字母数字与连字符",
      fields: [
        { key: "provider", label: "提供商类型", type: "enum", default: nil,
          options: PROVIDER_KINDS.map { |m| m[:id] }, optionLabels: labels_of(PROVIDER_KINDS) },
        { key: "api_base", label: "接口地址", type: "string", default: nil },
        { key: "api_key", label: "API 密钥", type: "secret", default: nil, secret: true },
        { key: "model", label: "该提供商的模型", type: "string", default: nil },
        { key: "api", label: "接口协议", type: "enum", default: nil,
          options: API_DIALECTS.map { |m| m[:id] }, optionLabels: labels_of(API_DIALECTS) },
        { key: "context_window", label: "上下文窗口", type: "int", default: nil, min: 4000, max: 1_048_576,
          presets: TOKEN_PRESETS,
          description: "4000 到 1048576；这个提供商的模型能吃下多少上下文，状态栏占比按它算" },
        { key: "max_output_tokens", label: "最大输出 Token", type: "int", default: nil, min: 1,
          presets: TOKEN_PRESETS,
          description: "一次回复最多生成多少 token。上下文压缩也用这个上限，思考 token 占同一额度；写小了，长会话压缩会因为摘要被截断而失败" },
        { key: "vision_model", label: "视觉回退模型", type: "string", default: nil }
      ]
    },
    {
      id: "subagents", prefix: "subagents", title: "子代理",
      description: "每个 [subagents.<profile>] 覆盖该内置角色的默认参数（仅支持内置工种，不能新建自定义名）", instanceHint: "内置角色 id",
      suggestions: %w[generalist implementer tester reviewer ops_runner],
      allowed_instances: %w[generalist reviewer scout reader deep judge editor implementer test_fixer build_fixer log_inspector git_detective tester ops_runner],
      fields: [
        { key: "external_executor", label: "执行器", type: "enum", default: nil,
          options: %w[claude codex agy antigravity],
          optionLabels: { "claude" => "Claude Code（claude）", "codex" => "Codex", "agy" => "Antigravity（agy）", "antigravity" => "Antigravity（旧配置）" },
          description: "留空由 WillDeep 执行。固定外部执行器仍受全局「外部子代理」权限和本次指令限制。" },
        { key: "external_mode", label: "agy 模式", type: "enum", default: nil, options: %w[plan accept-edits auto] },
        { key: "external_effort", label: "agy 推理强度", type: "enum", default: nil, options: %w[none low medium high xhigh max] },
        { key: "external_agent", label: "agy 代理名", type: "string", default: nil, format: "external_model" },
        { key: "model", label: "外部模型", type: "string", default: nil,
          description: "留空沿用「外部子代理」中的模型。原有的提供商与模型池设置会保留，切回内置执行器时生效。" },
        { key: "provider_profile", label: "提供商", type: "string", default: nil, ref: "providers" },
        { key: "models", label: "模型", type: "stringArray", default: [], format: "model_list",
          description: "按添加顺序选择，同一角色共用一个提供商；留空沿用默认模型" },
        { key: "model_selection", label: "选用模式", type: "enum", default: "round_robin",
          options: %w[round_robin random],
          optionLabels: { "round_robin" => "按顺序轮换", "random" => "每个新任务随机选择" },
          description: "每个新任务只选择一次，执行和恢复期间保持不变" },
        { key: "max_turns", label: "最大回合数", type: "int", default: nil, min: 1, max: 1000,
          description: "1 到 1000；不写时用这个职责的内置默认" },
        { key: "context_window", label: "上下文窗口", type: "int", default: nil, min: 4000, max: 1_048_576,
          presets: TOKEN_PRESETS, description: "4000 到 1048576" },
        { key: "token_budget", label: "Token 预算", type: "int", default: nil, min: 1000, max: 10_000_000,
          presets: TOKEN_PRESETS, description: "1000 到 10000000；用尽时交出部分结果，不判失败" },
        { key: "timeout_seconds", label: "超时（秒）", type: "int", default: nil, min: 10, max: 86_400,
          description: "10 到 86400" },
        { key: "max_consecutive_failures", label: "连续失败上限", type: "int", default: nil,
          min: 1, max: 20, description: "1 到 20" },
        { key: "worktree", label: "工作区", type: "enum", default: nil,
          options: %w[shared dedicated],
          optionLabels: { "shared" => "与主会话共用", "dedicated" => "独立工作区" } },
        { key: "tool_output_limit", label: "工具输出上限（字节）", type: "int", default: nil,
          min: 1024, max: 131_072, description: "1024 到 131072" },
        { key: "max_attempts", label: "验证重试次数", type: "int", default: nil,
          min: 1, max: 6, description: "1 到 6" }
      ]
    },
    {
      id: "worker_tiers", prefix: "worker_tiers", title: "Worker 档位",
      description: "每个 [worker_tiers.<档>] 把这一档兑现成哪个模型；显式配置压过网关默认表",
      instanceHint: "档位名，只能是 standard、advanced 或 expert",
      suggestions: %w[standard advanced expert],
      allowed_instances: %w[standard advanced expert],
      fields: [
        { key: "model", label: "模型", type: "string", default: nil,
          description: "这一档用的模型。基础档默认不绑定，派工时用各工种自己的模型；写上后会盖过工种自己的选择" },
        { key: "context_window", label: "上下文窗口", type: "int", default: nil, presets: TOKEN_PRESETS,
          description: "4000 到 1048576。不写时基础档 131072，进阶档与专家档 262144" },
        { key: "provider_profile", label: "提供商", type: "string", default: nil, ref: "providers",
          description: "改走另一个 [providers.<id>]；不写则沿用当前提供商的端点与凭据" }
      ]
    }
  ].freeze

  GROUPS = (STATIC_GROUPS + COLLECTION_GROUPS).freeze

  # 已知的提供商类型，供页面做候选。api_base 一律不给，避免我们猜错地址。
  KNOWN_PROVIDER_TYPES = PROVIDER_KINDS

  # 已知的子代理职责（展示建议与完整校验白名单）
  KNOWN_SUBAGENT_PROFILES = COLLECTION_GROUPS.find { |g| g[:id] == "subagents" }[:suggestions].freeze
  VALID_SUBAGENT_PROFILES = COLLECTION_GROUPS.find { |g| g[:id] == "subagents" }[:allowed_instances].freeze
  VALID_WORKER_TIERS = COLLECTION_GROUPS.find { |g| g[:id] == "worker_tiers" }[:allowed_instances].freeze
  EXTERNAL_CLI_NAMES = %w[claude claude_code claude-code codex agy antigravity].freeze

  class << self
    def static_groups
      STATIC_GROUPS
    end

    def collection_groups
      COLLECTION_GROUPS
    end

    def group(id)
      GROUPS.find { |g| g[:id] == id }
    end

    def collection_by_prefix(prefix)
      COLLECTION_GROUPS.find { |g| g[:prefix] == prefix }
    end

    # "providers.some-im" → {group: <collection>, instance: "some-im"}
    def split_collection(section)
      return nil if section.nil?
      name = section.to_s
      COLLECTION_GROUPS.each do |g|
        pre = g[:prefix] + "."
        return { group: g, instance: name[pre.length..-1] } if name.start_with?(pre) && name.length > pre.length
      end
      nil
    end

    # 某个规范节名对应的字段定义数组；未知节返回 []。
    # virtual 字段只是页面上的入口，文件里没有同名键，所以这里不返回它们，
    # 否则文件里那个真实的键会被当成未知键再列一遍。
    def fields_for(section)
      name = section.to_s
      static = STATIC_GROUPS.find { |g| g[:section] == name }
      return static[:fields].reject { |f| f[:virtual] } if static
      coll = split_collection(name)
      # 实例名非法时也给出模板字段：调用方按 editable 决定只读，页面不至于渲染成空卡片
      return coll[:group][:fields] if coll
      []
    end

    # 页面渲染用的字段，包含 virtual 字段
    def display_fields_for(section)
      name = section.to_s
      static = STATIC_GROUPS.find { |g| g[:section] == name }
      return static[:fields] if static
      fields_for(name)
    end

    def field_def(section, key)
      fields_for(section).find { |f| f[:key] == key.to_s }
    end

    # virtual 字段的类型定义，只给校验用；保存时由服务端改写成真实的键
    def virtual_field_def(section, key)
      name = section.to_s
      static = STATIC_GROUPS.find { |g| g[:section] == name }
      return nil unless static
      static[:fields].find { |f| f[:virtual] && f[:key] == key.to_s }
    end

    def secret?(section, key)
      f = field_def(section, key)
      !!(f && f[:secret])
    end

    # 节名对应的展示信息；未知节返回通用信息
    def section_info(section)
      name = section.to_s
      static = STATIC_GROUPS.find { |g| g[:section] == name }
      if static
        return { name: name, title: static[:title], description: static[:description],
                 groupID: static[:id], kind: "static", editable: true }
      end
      coll = split_collection(name)
      if coll
        return { name: name, title: coll[:instance], description: coll[:group][:description],
                 groupID: coll[:group][:id], kind: "collection", editable: valid_instance?(coll[:instance]) }
      end
      { name: name, title: name.empty? ? "其他顶层键" : name, description: "未收录的自定义节，只读",
        groupID: nil, kind: "unknown", editable: false }
    end

    # 实例名必须是非空、不含点号/方括号/空白的字符串，否则我们没法安全地写回节头
    def valid_instance?(name)
      s = name.to_s
      return false if s.empty? || s.length > 64
      s !~ /[\s\.\[\]"'#]/ && s.valid_encoding?
    end

    def valid_instance_name!(name)
      raise ArgumentError, "实例名不能为空" if name.to_s.strip.empty?
      raise ArgumentError, "实例名含非法字符：#{name.inspect}" unless valid_instance?(name.to_s.strip)
      name.to_s.strip
    end

    def section_name_for(group_id, instance)
      case group_id
      when "providers", "subagents"
        "#{group_id}.#{valid_instance_name!(instance)}"
      else
        g = group(group_id)
        raise ArgumentError, "未知分组：#{group_id}" unless g && g[:kind].nil?
        g[:section]
      end
    end

    # 生成新配置文件的模板：每个节带中文注释，secret 键只留注释提示。
    def template
      lines = ["# WillDeep 配置", "# 由 willdeep-config 插件生成", ""]
      STATIC_GROUPS.each do |g|
        next if g[:section] == ROOT && g[:id] == "root"
        lines << "# #{g[:title]}：#{g[:description]}"
        lines << "[#{g[:section]}]"
        g[:fields].each do |f|
          next if f[:virtual]
          if f[:secret]
            lines << "# #{f[:key]} = \"\"   # #{SECRET_NEVER_REVEAL}"
          elsif blank_default?(f)
            note = f[:description] ? "（#{f[:description]}）" : ""
            note += "；可选：#{f[:options].join(' / ')}" if f[:options]
            lines << "# #{f[:key]} =   # 未设置" + note
          else
            lines << "#{f[:key]} = #{TomlLite.dump_value(f[:default])}"
          end
        end
        lines << ""
      end
      COLLECTION_GROUPS.each do |g|
        lines << "# #{g[:title]}：#{g[:description]}"
        lines << "# [#{g[:prefix]}.<#{g[:instanceHint]}>]"
        g[:fields].each do |f|
          if f[:secret]
            lines << "# #{f[:key]} = \"\"   # #{SECRET_NEVER_REVEAL}"
          end
        end
        lines << ""
      end
      lines.join("\n")
    end

    def known_providers
      {
        types: KNOWN_PROVIDER_TYPES.map { |t| { id: t[:id], label: t[:label], apiBase: nil } },
        subagentProfiles: KNOWN_SUBAGENT_PROFILES
      }
    end

    # 默认值为空（nil / 空串 / 空数组）时模板里只写注释，不替用户落一个值
    def blank_default?(field)
      d = field[:default]
      d.nil? || d == "" || (d.is_a?(Array) && d.empty?)
    end

    # 校验一个 edits 元素里的值是否与 schema 类型相符。返回错误说明数组（空表示通过）
    def value_errors(section, key, value)
      field = field_def(section, key)
      field = virtual_field_def(section, key) if field.nil?
      return [] if field.nil? # 未知键由调用方的 unknown-key 策略处理
      case field[:type]
      when "int"
        return ["期望整数，得到 #{value.class}"] unless value.is_a?(Integer)
        # 有的整数键只有一组已知取值（配置版本就是），页面上是下拉框，
        # 但直接调工具也要拦，否则能写进运行时拒绝的值。
        allowed = field[:options]
        return ["取值必须是 #{allowed.inspect} 之一，得到 #{value}"] if allowed && !allowed.include?(value)
        # min/max 是 schema 对运行时校验区间的声明：缺了它，页面能存下任意整数，
        # 下一次任务加载才报错。
        low = field[:min]
        high = field[:max]
        if (low && value < low) || (high && value > high)
          ["取值必须在 #{low || '-∞'} 到 #{high || '+∞'} 之间，得到 #{value}"]
        else
          []
        end
      when "float"
        value.is_a?(Float) || value.is_a?(Integer) ? [] : ["期望数字，得到 #{value.class}"]
      when "bool"
        (value == true || value == false) ? [] : ["期望布尔值，得到 #{value.class}"]
      when "string", "secret"
        return ["期望字符串，得到 #{value.class}"] unless value.is_a?(String)
        return ["密钥不能为空字符串（要清空请用 unset）"] if field[:type] == "secret" && value.strip.empty?
        # 有些字符串字段的格式是运行时硬校验的：写错了整份配置都加载不了。
        # schema 只标 format，校验口径与 Rust 端保持一致。
        case field[:format]
        when "external_model"
          return [EXTERNAL_MODEL_ERROR] unless valid_external_model?(value)
        when "socket_addr"
          return ["必须是 IP:PORT（如 127.0.0.1:9857、[::1]:9857），得到 #{value.inspect}"] unless valid_socket_addr?(value)
        when "intake_origin"
          return ["必须是 http(s) origin，不带路径、查询或账号密码，得到 #{value.inspect}"] unless valid_intake_origin?(value)
        end
        []
      when "enum"
        (field[:options] || []).include?(value) ? [] : ["取值必须是 #{field[:options].inspect} 之一"]
      when "stringArray"
        return ["期望字符串数组，得到 #{value.class}"] unless value.is_a?(Array)
        return ["数组元素必须是字符串"] unless value.all? { |v| v.is_a?(String) }
        if field[:format] == "model_list"
          return ["模型名须为 1 到 256 字节，不含控制字符或首尾空白"] if value.any? { |v| v.empty? || v.match?(/\A[[:space:]]|[[:space:]]\z/) || v.bytesize > 256 || v.match?(/[[:cntrl:]]/) }
          return ["模型列表不能重复"] unless value.uniq.length == value.length
        end
        []
      else
        []
      end
    end

    def valid_external_model?(value)
      value.is_a?(String) && value.bytesize.between?(1, 256) && !value.match?(/\A[-[:space:]]|[[:space:]]\z|[[:cntrl:]]/)
    end

    # 与 Rust 的 SocketAddr::from_str 同口径：数字 IP 加端口，不接受 localhost
    # 这类主机名。IPv6 必须写成 [addr]:port。
    def valid_socket_addr?(value)
      text = value.to_s
      host, port =
        if (m = text.match(/\A\[([^\[\]]+)\]:(\d+)\z/))
          [m[1], m[2]]
        elsif (m = text.match(/\A([^:\[\]]+):(\d+)\z/))
          [m[1], m[2]]
        end
      return false if host.nil? || port.to_i > 65_535
      # IPAddr 会顺手接受 CIDR 和带 zone 的写法，Rust 的 SocketAddr 不认。
      return false if host.match?(%r{[/%\s]})
      ip_literal?(host)
    end

    # 与 Rust 的 check_intake_public_url 同口径：空串合法；非空必须是 http(s)
    # origin。放行大小写、单个尾部斜杠、显式端口和国际化域名；路径、查询、
    # 片段、凭据与空白一律拒绝。
    def valid_intake_origin?(value)
      trimmed = value.to_s.strip
      return true if trimmed.empty?
      m = trimmed.match(/\Ahttps?:\/\/(.*)\z/i)
      return false if m.nil?
      authority = m[1]
      authority = authority[0...-1] if authority.end_with?("/")
      return false if authority.empty? || authority.include?("@")
      return false if authority.match?(%r{[/\\?#]})
      return false if authority.each_char.any? { |ch| ch.match?(/[[:space:][:cntrl:]]/) }
      if authority.start_with?("[")
        ipv6 = authority.match(/\A\[([^\[\]]+)\](?::(\d+))?\z/)
        return false if ipv6.nil? || ipv6[2].to_i > 65_535
        return ip_literal?(ipv6[1])
      end
      port = authority[/:(\d+)\z/, 1]
      return false if port && port.to_i > 65_535
      host = authority.sub(/:\d+\z/, "")
      !host.empty? && !host.include?(":")
    end

    def ip_literal?(host)
      IPAddr.new(host)
      true
    rescue IPAddr::Error, ArgumentError
      false
    end
  end
end
