# MuseTerm 同网后台聊天：回环端到端验证

日期：2026-12-02。先在 WillDeep `0.171.0-rc1` 的开发工作树执行，并在以当前主线为基线的 `0.172.0-rc1` 候选上复跑。MuseTerm / Android 客户端改动见各自仓库。

## 环境与隔离

- 独立临时 `WILLDEEP_HOME`；**未**连接、启动或升级用户正在运行的 Daemon。
- 本地**假** OpenAI 兼容模型（`fake_model.py`，回固定文本，不联网、无真实账号）。
- 环境变量白名单：不继承 Provider 凭据、代理或 shell 覆盖；关闭遥测。
- **没有**任何终端前端、MuseTerm 标签或 PTY；会话全部由 Daemon 持有。
- 网关绑定 `127.0.0.1:0`（系统分配端口），不涉及公网、中继或实机。

## 复现

```bash
cargo build -p willdeep --bin willdeep
python3 -I docs/verification/mobile-lan/e2e_runner.py
```

`e2e_runner.py` 用标准库实现最小 RFC6455 客户端，只信任网关下发的 DER 证书，保留主机名校验。

本次结果：**8/8 通过**，机器可读记录见 `e2e-result.json`，可读摘要见 `e2e-result.md`。

## 覆盖（`e2e-result.json` 记录实际结果）

| 场景 | 断言 |
|---|---|
| Daemon 缺失 | `mobile-lan` 拒绝启动，Daemon 保持停止 |
| 无终端标签 | 只有 `workspace.register` 的本地 fixture；网关后台创建会话 |
| 创建约束 | 未登记工作区 `session.create_registered` 返回 `not_found` |
| 配对与 TLS | 临时端口、DER-only 信任、一次性认领、重复认领 401、两设备互相隔离 |
| 桌面会话首发 | Mac 创建并授权只读→发送；手机首次发中文/多行，正文原样 |
| ACK 丢失 | 断开后重连仅 `request.status` 对账为 `accepted`；宿主只有 1 个 Turn |
| 新建权限 | 未授权即拒绝；授权后手机连续新建两个会话，第二个 ACK 丢失后按原请求对账，不重复创建 |
| 独立会话 | 两会话分别 `session.select` 和发送，各自独立历史；重连回到同一选中会话 |
| 撤权 | 收回新建权后新旧创建请求被拒，既有会话仍在；收回会话后选择被拒 |
| 设备撤销 | 撤销设备关闭连接（1008），旧 bearer 再连 401 |
| 网关退出 | `stop` 后原 Daemon PID 不变、仍在运行 |

## 未覆盖（如实标注）

- 未在真实 Android 手机/模拟器执行；Android 侧仅有 JVM/Compose 编译级验证。
- 未在第二台真实局域网机器验证；本验证走回环。
- 未跑完整 cargo 测试套件；只跑 `lan_chat` 单元测试与上述回环端到端。
- 逐设备撤销只按“关闭其 WebSocket 且拒绝后续连接”验证，不做帧级并发压测。
