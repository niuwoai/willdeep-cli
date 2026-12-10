# develop 日常只做语法检查，完整 CI 只在版本 tag 运行

日期：2026-12-10。候选版本：0.187.0-rc1。既有项目迭代，未安装、未公开发布。

## 问题

develop 的每次推送和 PR 都会跑完整 CI：macOS 与 Ubuntu 的完整测试、两个 Linux 架构的 `cargo test`、WSL ABI 冒烟，都要先构建前端再编译整个 workspace。日常开发的大多数改动并不需要这套全量验证，却被它占住 runner 和等待时间。同时，develop 的分支保护把 `Linux x86_64-unknown-linux-gnu` 列为必需检查，没有这套检查的推送会被远端直接拒绝，连补版本号这类小改动也合不进去。

日常真正需要的是快速语法反馈；完整编译与测试放到发版前做一次。

## 决策

- `ci.yml` 只在版本 tag（`v*`）和 `release.yml` 的 `workflow_call` 上运行，保留 `test`、`linux-architectures`、`wsl-smoke` 三个重 job。`release.yml` 的 `verify` 继续复用完整 CI，因此 `Linux x86_64-unknown-linux-gnu` 检查仍随每次发版执行。
- 新增 `syntax.yml`，在 develop/main 推送和 PR 上只跑一个轻量 job：`cargo fmt --all -- --check` 作为 Rust 解析检查，`ruby -c`、`node --check`、`bash -n` 覆盖脚本语法。不安装项目依赖、不构建前端、不编译 workspace、不跑测试。
- 删除 develop 分支保护的必需检查 `Linux x86_64-unknown-linux-gnu`。禁止强制推送、禁止删除分支、管理员同样受限等其他保护保持不变。

## 影响

日常推送和 PR 不再产生 `Linux x86_64-unknown-linux-gnu` 等完整检查，分支保护也不再等它们。语法检查仍会运行并给出结果，但它不是必需检查，失败不会阻塞 develop。完整 CI 的通过由发版 tag 流程负责；合并进 develop 的代码在发版时会重新验证。

## 验证边界

本决策的验证是：删除必需检查后，带版本号与 CHANGELOG 的 develop 推送能被接受；下一次日常推送或 PR 只出现 `Syntax checks`，不再调度三个重 job；打 `v*` tag 时 `release.yml` 仍调用完整 CI。本地用 `actionlint` 校验工作流语法并跑 `scripts/test/ci_self_hosted_attempt_test.rb`，这不替代 GitHub 上的实际派发。
