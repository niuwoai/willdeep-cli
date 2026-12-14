# 本地与 GitHub Remote 校验分层及按分类跳过

日期：2026-12-15

## 背景

在 [2026-12-10-ci-syntax-only-until-tag.md](2026-12-10-ci-syntax-only-until-tag.md) 将日常 PR 精简为轻量语法检查后，发版 tag 触发的远程 CI 仍存在三类明显冗余：

1. `ci.yml` 与 `release.yml` 同时监听 `push.tags: ['v*']`，且 `release.yml` 又通过 `workflow_call` 复用 `ci.yml`，导致每个版本 tag 并发跑两套一模一样的完整 CI。
2. `test (ubuntu-latest)` 与 `linux-architectures (x86_64-unknown-linux-gnu)` 在相同架构上重复跑了两遍完整的 `cargo test --workspace`。
3. 开发者本地已在 macOS 跑过 `fmt`、`clippy`、`check_source_size`、前端/脚本自检与局部测试，但发版时 GitHub Actions 仍无条件重新分配昂贵的 `macos-latest` runner 并全量重跑同类检查。

## 决策：6 个校验分类与本地 / Remote 分工

统一以 `scripts/ci_verify_plan.rb` 作为分类清单与跳过规则的唯一真相源：

| 分类 | 内容 | 主责 | 默认发版行为 |
| :--- | :--- | :--- | :--- |
| `static` | `cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`check_source_size.rb`、`web yarn lint`、`examples/ci` 语法 | 本地（PR 保留 `syntax.yml`） | 远端默认跑；本地跑完后可用 `ci-skip: static` 跳过 |
| `macos-test` | `test (macos-latest)` 完整套件 | 本地（macOS） | **远端发版默认跳过**（`release.yml` 的 `macos` job 仍编译 universal release 包）；传 `ci-skip: none` 可强制跑 |
| `eval-scripts` | `model_eval`、`p0_eval_tasks`、`agent_reliability`、`agent_metrics`、`prompt_rsi`、`eval_execution`、`feedback_health`、`ci_self_hosted_attempt` 等 Ruby 离线自检 | 本地 | 远端默认跑；本地跑完后可用 `ci-skip: eval-scripts` 跳过 |
| `web-plugins` | `config_web_bridge_test.mjs`、`integrations/magpie` 插件契约 | 本地为主 | 远端默认跑；本地跑完后可用 `ci-skip: web-plugins` 跳过 |
| `linux-rust` / `linux-rust-e2e` | Ubuntu x86_64 `cargo test --workspace`（含 `headless_runtime` 等集成测试） | GitHub Remote | 远端默认跑全量；`linux-rust-e2e` 可降级为仅 `--lib`；`linux-rust` 仅应急跳过 |
| `aarch64` / `wsl-smoke` / `release-packaging` | `Linux aarch64-unknown-linux-gnu`、`WSL ABI smoke`、SDK `cargo publish --dry-run`、`npm_willdeep` 契约与 `npm pack --dry-run`、四端真实构建 | GitHub Remote | 远端默认必跑；`SDK`/`npm` 合同在 Linux 下始终保留 |

## 工作流与本地闭环

1. **消除纯冗余**：
   - `ci.yml` 移除 `push.tags: ['v*']`，只保留 `workflow_call` 与 `workflow_dispatch`。
   - `ci.yml` 将 `test` 拆为 `test-linux` 与 `test-macos`（跳过 `macos-test` 时直接不分配 macOS runner）。
   - `linux-architectures` 移除与 `test-linux` 重复的 `x86_64-unknown-linux-gnu`，仅保留 `aarch64-unknown-linux-gnu`。
2. **本地一键验收**：运行 `ruby scripts/local_verify.rb --version 0.192.0`，跑完本地负责的分类后自动打印建议的 annotated tag 命令：
   ```bash
   git tag -a v0.192.0 -m "Release v0.192.0" -m "ci-skip: static,macos-test,eval-scripts,web-plugins"
   git push origin v0.192.0
   ```
3. **远端精准跳过**：
   - 推普通 lightweight tag 时，`release.yml` 的 `plan` job 忽略 commit message，安全回落到默认策略（跳过 `macos-test`，其余全部验证）。
   - 推 annotated tag 时，`plan` job 解析 tag 注释中的 `ci-skip:` 与 `ci-skip-tests:`（并严格校验白名单防注入）。
   - 也支持通过 GitHub Actions `workflow_dispatch` 手动指定 `tag`、`skip_groups` 和 `skip_rust_tests`。

## 验证边界

本地使用 `actionlint` 校验全部 workflow YAML，运行 `scripts/test/ci_self_hosted_attempt_test.rb` 与 `scripts/test/ci_verify_plan_test.rb`（覆盖真实临时 Git 仓库下的 lightweight/annotated tag 解析、非法参数拒绝与 `local_verify.rb` CLI）；实际 GitHub Actions 调度表现将在下一次发版或手动 dispatch 时验证。
