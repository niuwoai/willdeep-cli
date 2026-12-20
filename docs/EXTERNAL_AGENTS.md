# 将子任务交给 Claude Code、Codex 和 Antigravity

WillDeep 内置支持把有明确输入、输出和验收条件的子任务交给本机安装的 `claude`（Claude Code）、`codex` 或 `agy`。权限通过 WillDeep 全局配置 `[external_agents]` 管理，无需按会话单独配置。主模型负责拆解、选择工种和收回结果，WillDeep 负责检查权限、控制写入、运行验收并保存回执。外部 CLI 使用各自的登录状态和额度，可能把简报和文件内容发送给对应服务。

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

Web 输入框支持直接输入或从候选中选择 `@agy`、`@codex`、`@claude`；候选只展示已启用、已配置且本机可执行的外部 CLI，内部以 `@external:<name>` 传递。`@antigravity` 和 `@claude-code` 作为别名归一化到对应执行器；`@ChatGPT` 当前没有独立执行器契约，不会产生派工目标。否定优先于 @ 提及：例如「@agy 但不要派给 agy」不会启动外部任务；示例、条件句和「只是讨论」也不会授权。语义不确定时保持主会话，不创建外部任务。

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

- 每次尝试重新建立临时目录。最多声明 64 个只读输入和 16 个批准写入的目标。只接受普通 UTF-8 文本，单文件至多 512 KiB，输入和输出各至多 2 MiB。新文件必须有已存在的父目录。隐藏路径、链接、明显凭据和未声明的输出会被拒绝。
- 简报通过标准输入传递。不会自动附带完整会话、共享黑板、技能正文或验收命令。宿主清理子进程环境，保留 CLI 登录和运行所需的少量路径与语言设置。临时目录限制交换范围，不能保证第三方进程完全无法读取机器上的其他内容。只应使用可信 CLI 和适合共享的数据。
- 外部任务不能使用 MCP、工作流节点、`ops_runner`、一次性命令或内置模型升档。只读策略、禁网策略或无法由 CLI 执行的硬令牌预算会阻止派工。常见直接启动外部代理的 Shell 命令会被拒绝。命令识别无法覆盖任意脚本或包装程序。
- 每次导入前都会核对原文件、输出路径和授权。写任务必须提供宿主验收命令。通过文件检查的改动先导入工作区，再由 WillDeep 运行验收。失败时携带诊断重新派给同一执行器，沿用该工种的尝试次数，最多 6 次。达到上限时保留已导入的改动并报告失败，供主模型检查。
- 只读任务可以不带验收，此时显示未验证。超时、非零退出、缺失终态或响应截断不能作为成功。只有宿主验收通过才会记入通过回执。运行历史会记录执行器、可用的用量数据和宿主检查结果。

## 回归检查

```sh
cargo test --locked -p willdeep-core --lib -- external_ delegation
cargo test --locked -p willdeep --bin willdeep -- external_ agy_cmd
ruby scripts/test/external_agents_config_test.rb
node scripts/test/config_page_test.mjs
```

Unix 集成用例 `external_catalog_repairs_only_after_a_real_host_check` 使用临时的模拟 CLI。第一轮故意写入错误内容并声称成功。只有宿主验收失败、第二轮接到诊断并写入正确内容，才能生成通过回执。还应分别在真实登录的 Codex 和 agy 上检查只读任务、批准写入、执行中撤权及异常断开。
