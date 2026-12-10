# q4 测试进程内存现场

日期：2026-12-08。范围：通过 SSH 在 q4 远程服务器读取的进程、内存与 CI 日志；未检查本地 Mac 的内存。

## 已核实事实

- 一次 `ps` 采样显示 PID 1473470，进程名 `willdeep-c61c52…`，RSS 7,257,300 KiB，约 6.92 GiB。后续排查时该 PID 已退出，无法再获取它的堆栈或 `smaps_rollup`。
- 实际常驻 daemon 是 PID 2009，命令参数识别为 `daemon run`，可执行文件 `/home/willdeep/.local/bin/willdeep`，归属 `willdeep-daemon.service`。
- daemon 采样 RSS 5,036 KiB、PSS 3,058 KiB；其 systemd 进程组 `MemoryCurrent=5537792` bytes，`MemoryPeak=46759936` bytes。这些值不能代表历史所有版本的 daemon 行为。
- GitHub Actions runner 正在运行 `cargo test --workspace`。父链为 Runner.Worker PID 1469230 → bash PID 1471587 → cargo PID 1471588。
- runner 工作区存在可执行文件 `target/debug/deps/willdeep-c61c523be4c20320`，匹配高 RSS 进程名。CI 日志记录它是 `unittests src/main.rs`。
- CI 日志 UTC 2026-12-07 22:06:22 开始运行 2,109 项测试；22:07:37 完成，2,104 通过、0 失败、5 忽略，耗时 74.97 秒。
- runner systemd 进程组 `MemoryPeak=7624781824` bytes，约 7.10 GiB；该值包含整个进程组，不能当作单个 PID 的精确峰值。
- `nproc=16`；运行命令未显式指定 `--test-threads`。这说明默认可能并发执行多个测试，尚不能单凭此证明 7 GB 的具体分配来源。
- 高占用进程存在时整机 `MemAvailable` 约 743 MiB；它退出后一次采样回升到约 6,184 MiB。

## 当前结论与限制

约 7 GB 的占用来自 CI 单元测试进程，不是上述常驻 daemon。模型引擎 basalt 自身当时驻留约 22 GB，测试进程与模型共享这台 32 GB 机器，造成瞬时内存紧张。

该测试进程已退出，未在现场记录堆分配归属；尚不能把具体原因归咎于某个测试、内存泄漏或某个缓存。源码候选与进一步验证应与已证实事实分开。

## 源码核对

本地共享 CI 动作 `.github/actions/ci-test/action.yml:57` 直接执行 `cargo test --workspace`，未在该命令中指定测试线程数。因此同一测试进程内并行测试可能叠加内存，但单凭并行数不能解释精确的 7 GB 来源。

`crates/willdeep-core/src/token_estimate.rs:13` 使用字符遍历进行 token 估算，并未在这条路径加载 tokenizer 词表。只读源码调查找到数十 MB 级图片解码/缩放夹具、约 720 KB 的长 diff 等候选，没有找到足以解释 7 GB 的确定分配路径。不能把它写成“tokenizer 导致”或已经确认的泄漏。

本地源码不保证与远程测试提交完全相同。未重跑整套 CI、未采到已退出进程的堆分配，因此具体大内存测试及分配器保留行为仍未归因。

## 已按用户指令设置 6 GiB 上限

对 `actions.runner.niuwoai.willdeep-q4-pub.service` 执行持久化的 `systemctl set-property ... MemoryMax=6G`。覆盖该服务及其所有子进程合计的 cgroup 内存，不是每个子进程各 6 GiB。

核验结果：

- systemd `MemoryMax=6442450944`；cgroup `memory.max=6442450944`。
- 持久配置：`/etc/systemd/system.control/actions.runner.niuwoai.willdeep-q4-pub.service.d/50-MemoryMax.conf`（由 systemd 自动生成，不应手改）。
- 服务仍 active，MainPID 1939，与设置前一致；未重启或主动取消 CI。
- 核验时 `memory.events` 的 `oom`、`oom_kill`、`oom_group_kill` 均为 0。
- 仅设置内存硬上限；swap 上限仍为原来的 infinity。后续任务若触及内存硬上限且无法回收，可能被 cgroup OOM 终止。
- 同机另一个 `actions.runner.niuwoai.q4-linux-x64.service` 未调整，因此这不是两个 Runner 的共享 6 GiB 总池。

撤销本次上限的命令：`systemctl set-property actions.runner.niuwoai.willdeep-q4-pub.service MemoryMax=infinity`。

