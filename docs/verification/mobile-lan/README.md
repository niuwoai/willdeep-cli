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

## 独立公网中继试点：本地验收

```bash
cargo build --locked -p willdeep --bin willdeep --example mobile_pairing_test_relay
```

```bash
ruby docs/verification/mobile-lan/relay_pilot.rb
```

该试点独立于 WillDeep 广播中继，不需账号或现有中继配置。脚本在一次性 `WILLDEEP_HOME` 启动真正的 Daemon 与受限网关；两个本地连接器分别通过 WebSocket 主动连接中继，HTTP 和 WebSocket 都保留内层证书信任及主机名校验。报告写到 `target/mobile-relay-pilot/`；角色凭据、五分钟认领码和设备凭据仅存在进程内存/管道，不出现在命令行、地址或报告。

验收包括错误角色 401、真实五分钟配对与重复认领 401、默认无会话权限、授权后的只读快照、撤销时在线隧道收到关闭帧且不能重连，以及隔离 Daemon 的 PID 未变。外层仅在本地回环使用 WS；未来公网验收应由一台专用测试主机的 HTTPS 反代终止 WSS，反代仅指向回环上的该中继，不要开放中继直连端口或混用现有 WillDeep 入口。试点只允许预先配置的两个角色凭据，有限寿命，不能作为面向多用户的生产签发服务。

### 复用现有 WillDeep 广播 WSS

兼容层复用 `/ws/broadcast/<room>` 和 Authorization 头，不加入已有业务房间。测试为每条内层 TLS 流生成独立房间和连接 ID；现网广播入口不会收到明文认领码或会话正文。

将 `cdnproxy_broadcast_fixture.go.in` 作为 `cmd/museterm-relay-fixture/main.go` 放到独立的 cdnproxy 检出，再构建该 Go 命令。按下列命令将它交给脚本；fixture 只会在 IPv4 回环挂载 cdnproxy 实际的广播处理器，脚本不会连接公网地址：

```bash
MOBILE_BROADCAST_FIXTURE=target/cdnproxy-broadcast-fixture ruby docs/verification/mobile-lan/relay_pilot.rb
```

已用 cdnproxy `e60f17e` 本地广播实现跑通 7 项，包括同房不同 Bearer 无法配对；报告位于 `target/mobile-broadcast-pilot/`。

切换到正式 `mobile-public` CLI 入口时，不再用试点的主机连接器，手机侧仍由测试连接器模拟：

```bash
MOBILE_PUBLIC_GATEWAY=1 MOBILE_BROADCAST_FIXTURE=target/cdnproxy-broadcast-fixture ruby docs/verification/mobile-lan/relay_pilot.rb
```

`0.177.0-rc1` 跑通 8 项，新增两条并发 TLS 流共享一个公网上的逻辑房间且彼此隔离；报告位于 `target/mobile-public-gateway/`。这些是隔离的回环验证，不证明已部署的公网版本支持相同配置、跨实例 Redis 转发，或 Android 真机使用 4G/5G 可达。

### 现网探测与 Android 验收

`public_wan_probe.rb --probe` 用临时 Daemon 和随机房间验证现有公网 WSS 可连接和传递固定证书的 HTTPS 健康检查，不接触已有配对或会话。

`public_wan_probe.rb --phone` 另需装有同签名的 `PublicRelayLivePairingTest` 测试 APK 和唯一授权的 USB 手机。测试会短暂关闭 Wi-Fi，并先确认 Android 默认网络为已验证蜂窝。USB 反向通道只传临时配对码和测试阶段标记，不承载业务流量；配对、认领、会话和撤销都走现有公网 WSS。测试不保存设备凭据，结束时移除自己创建的反向端口、恢复原 Wi-Fi 开关并停止临时 Daemon。报告写入 `target/mobile-public-wan/`，只包含阶段结果。

## 未覆盖（如实标注）

- 未在真实 Android 手机/模拟器执行；Android 侧仅有 JVM/Compose 编译级验证。
- 未在第二台真实局域网机器验证；本验证走回环。
- 未跑完整 cargo 测试套件；只跑 `lan_chat` 单元测试与上述回环端到端。
- 逐设备撤销只按“关闭其 WebSocket 且拒绝后续连接”验证，不做帧级并发压测。
