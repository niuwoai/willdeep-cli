# 将子任务交给 Claude Code、Codex 和 Antigravity

WillDeep 内置支持把有明确目标的子任务交给本机安装的 `claude`（Claude Code）、`codex` 或 `agy`。权限通过 WillDeep 全局配置 `[external_agents]` 管理，无需按会话单独配置。主模型负责拆解、选择工种和收回结果，WillDeep 负责检查授权、准备工作区、记录审计并保存回执。外部 CLI 使用各自的登录状态和额度，可能把简报和工作区内容发送给对应服务。

## 选择允许的执行器

在「设置 → 外部子代理」全局配置 Claude Code、Codex 和 agy。新会话读取保存的设置。

| 设置 | 行为 |
| --- | --- |
| 禁止使用 `off` | 即使指令点名、角色已绑定或开启完全访问，也禁止外派给它。 |
| 仅按本次明确指令 `ask` | 默认值。主模型须收到本次用户明确许可。手动选择已标明执行器的只读角色也算一次明确选择。 |
| 允许主模型自动派工 `auto` | 这是主模型的默认派工路径。对适合拆成边界清晰子任务的工作，主模型应优先调用 `spawn_agent` 并传入 `executor`。本次指令中的禁止仍然优先。 |

把授权放在请求开头，任务详情另起一行。下面几种说法可以直接使用。

- 「这次只允许 Codex 做审查，禁止派给 agy。」
- 「用 Claude Code 帮我审查代码。」
- 「可以把任务派给 agy，禁止使用 Codex。」
- 「这次不要使用外部子代理。」
- 「允许使用 Claude Code、Codex 和 agy。并行检查解析器和配置页，主模型负责复核。」

明确禁止在本次执行期间持续生效。仅提及工具名称、引用示例或讨论设置不构成授权。支持原样发送消息的客户端还可以在第一行写 `/delegate claude`、`/delegate codex`、`/delegate agy`、`/delegate claude,codex,agy` 或 `/delegate none`。这组指令限制外部执行器的范围，内置执行器仍可用。

在 Web 或终端输入 `@`，从「外部执行器」中选择 agy、codex 或 Claude Code。输入 `@ag` 能同时找到 agy、内置角色和匹配的文件。输入 `@external:ag` 只查外部执行器。点击或按 Enter、Tab 将引用插入草稿，发送时使用 `@external:<name>`。候选要求运行 WillDeep 的主机能找到工作区之外的可执行文件，且对应设置为 `ask` 或 `auto`。

可以在同一条消息里选执行器和文件，例如 `@external:codex 检查 @file:"src/中文 file.rs"`。文件名中的引号和 `@` 不参与授权判断；消息中另外写的“禁止外派”仍会阻止派工。

也可以直接输入 `@agy`、`@codex`、`@claude`，或写「请用 agy 看一下最近的提交」。`@antigravity` 和 `@claude-code` 分别指向 agy 和 Claude Code。`@ChatGPT` 当前没有独立执行器。「@agy 但不要派给 agy」中的禁止优先，示例、条件句和仅讨论工具的消息也不会触发点名派工。

主会话处理新的用户指令时会更新可选执行器，撤销对应的排队和运行中授权。取消不能收回已经发给外部服务的数据或撤回已经导入的文件。恢复、重放或继续历史任务不会重新获得外派许可。对结果不明确的执行，先检查已有改动，再决定是否发起新任务。

## 配置与派工

在可执行文件搜索路径中安装相应 CLI，并先用该工具自己的登录方式完成认证。未安装时不会向主模型提供该选项。以下示例允许自动选择 Codex，并要求逐次点名 agy。

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "ask"
# claude_model = "sonnet"
# codex_model = "..."
# agy_model = "..."
```

如果需要让审查角色固定交给 Claude Code 或 Codex，可以在现有的 `[subagents.reviewer]` 中设置 `external_executor = "claude"` 或 `"codex"`。agy 也支持旧名称 `antigravity`。绑定时优先采用角色的单个 `model`，再使用全局外部模型，留空由 CLI 选择。内置提供商和模型池会保留。固定角色不能临时改派到另一家，外部执行器受禁用或不可用时会明确报告阻断。

主模型可以在一次 `spawn_agent` 调用里单独指定执行器。`@agy`、`@codex`、`@claude` 和 `@external:<name>` 都必须映射到同名的 `executor` 字段。`run_command` 直接启动这些 CLI 会被拒绝，拒绝后应改用结构化的 `spawn_agent` 派工，而不是重试 Shell。以下示例假设仓库中已有独立测试和输出目录。

```json
{
  "profile": "generalist",
  "executor": "codex",
  "prompt": "根据已有测试修复解析器。不要更改测试。",
  "task": {
    "goal": "使空输入返回空列表",
    "read_files": ["tests/parser.test.mjs"],
    "write_files": ["src/parser.mjs"],
    "verifier": { "command": "node --test tests/parser.test.mjs" },
    "max_attempts": 2
  }
}
```

## 执行边界与结果

- 普通交互派工直接使用当前授权工作区或 WillDeep 准备的独立 worktree。`read_files` 是上下文提示，不是可见文件白名单。只有信任该执行器、工作区和外部服务时才启用它。
- 普通 AGY 派工通过授权后，Runtime 直接运行 `agy --mode auto`，不套用宿主沙箱，也不传 `--sandbox`。`--dangerously-skip-permissions` 与 `toolPermission=always-proceed` 会自动批准工具请求。命令可能访问工作区外的内容，不能依赖逐项确认来阻止破坏性操作。若继承了禁网策略，WillDeep 会在启动前拒绝这次派工。
- 普通 Codex 派工直接启动 CLI，由 Codex 对生成的命令使用 `workspace-write`，避免重复初始化系统沙箱。CLI 本身可在工作区外维护本机登录和运行状态；继承禁网策略时不会启动。`--ignore-user-config` 仍允许 Codex 使用自身的登录状态，但不载入用户配置文件。
- 普通 Claude Code 派工使用 `bypassPermissions`，保留已启用的宿主沙箱和独立临时目录。需要支持 `--safe-mode` 的 Claude Code；`--setting-sources user` 允许 CLI 使用自己的用户级认证与模型设置，不加载项目或本地项目设置。安全模式关闭个人自定义钩子、插件等扩展，不替代组织的强制策略。
- 明确只读的手动子任务仅传入暂存文件并拒绝文件改动。Issue 等不可信文本分析使用空目录和受限工具，不继承普通交互派工的自动批准。
- 点名派工或宿主自动派工取得回执后，主模型只做总结，不能再调用工具。`spawn_agent` 事件里的 `executor` 标明目标；是否完成任务要看执行器的实际报告、变更和验证结果。失败信息只显示退出状态及固定诊断类别，不回显未经审查的 stderr。
- 简报通过标准输入传递。不会自动附带完整会话、共享黑板、技能正文或宿主验收命令。宿主清理子进程环境，保留 CLI 登录和运行所需的少量路径与语言设置。凭据、环境变量和外部报告仍按现有规则脱敏，工作区内适合共享的数据才应发送给第三方 CLI。
- 外部任务不能使用 MCP、工作流节点、`ops_runner`、一次性命令或内置模型升档。常见直接启动外部代理的 Shell 命令会被拒绝。命令识别无法覆盖任意脚本或包装程序。
- 外部写入不再强制要求只读 staging 或宿主 verifier。若任务提供 verifier，WillDeep 仍会在外部执行后运行它；无 verifier 的报告会标记为未验证。授权在运行中撤回时立即终止外部进程，已产生的工作区改动保留给主模型检查，不会伪装成成功。
- Codex 发出的配置提示和待办列表收尾不是任务结果。只有完整结束的一轮中的最终回答可用。顶层错误、失败的轮次、只有进度或部分回答时，WillDeep 不会将其视为成功。
- 超时、非零退出、缺失终态或响应截断不能作为成功。运行历史会记录执行器、可用的用量数据、工作区变更路径和宿主检查结果。外部失败会终止当前外部路由，主模型不得改用内置工具冒充外部任务已完成。

## 回归检查

```sh
cargo test --locked -p willdeep-core --lib -- external_ delegation
cargo test --locked -p willdeep --bin willdeep -- external_ agy_cmd
ruby scripts/test/external_agents_config_test.rb
node scripts/test/config_page_test.mjs
```

Unix 集成用例 `external_catalog_repairs_only_after_a_real_host_check` 使用临时的模拟 CLI。第一轮故意写入错误内容并声称成功。只有宿主验收失败、第二轮接到诊断并写入正确内容，才能生成通过回执。还应分别在真实登录的 Codex 和 agy 上检查只读任务、批准写入、执行中撤权及异常断开。
