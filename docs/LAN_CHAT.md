# MuseTerm 移动端后台聊天接续

在 MuseTerm 的「移动端接入」开启网关后，可以用 WillDeep Android 接回 Mac 上的 **WillDeep Daemon 会话**。在 Mac 上创建或选择会话，不需要任何终端标签。手机可以在获权会话里查看历史，另获授权后发送首条消息或续聊。若宿主也授予该设备新建权限，手机可在指定的已登记工作区新建独立会话；新建不会发送消息，也不会自动取得发送权。

## 进程与权限

- MuseTerm 默认不启动网关。用户显式启用时，MuseTerm 用选定的二进制运行 `willdeep mobile-lan --bind <私有IPv4:端口>`。端口 `0` 由系统分配。网关只配合声明 `session.create_registered` 的已运行且健康的 Daemon。它不替用户启动、升级、替换或重启 Daemon。未运行时由 Mac 显式启动，工作区未登记时先在 WillDeep 本地登记。
- 局域网模式只监听明确选定的 RFC1918 IPv4，同网首版限同一个 `/24`，回环入口供本机验证。Android 只把网关证书用于当前配对，保留主机名校验。局域网配对直接连接网关。
- 用户显式开启公网模式时，MuseTerm 启动 `willdeep mobile-public`。网关只监听系统分配的 `127.0.0.1` 端口，临时证书的 IP SAN 也是 `127.0.0.1`。两种模式都使用五分钟一次性认领。
- 配对设备有独立 bearer，服务端只保留摘要，最长 12 小时；进程退出令凭据与授权立即失效。配对本身不共享会话、不允许新建。Mac 可逐设备授权查看多条指定会话，再逐会话授予 15 分钟发送权；也可独立授予某一已登记工作区的新建权。不发工作区路径、Runtime Token、Provider API Key、环境变量、审批材料、工具输出、原始 PTY 或附件。
- 收回新建权只关闭新建，不删除已创建的会话或既有的聊天授权。收回会话或设备会拒绝后续命令并清除对应快照；设备撤销会关闭其连接。准入和撤销串行处理，已经受理的后台工作不受撤销影响。旧聊天会话仍留在原 Daemon。

## 本机管理

网关 stdout 首行 `{"type":"ready","base_url":"https://<ip>:<port>"}`。公网模式等待外层 WebSocket 握手完成后才发送 `ready`。随后 stdin/stdout 交换 NDJSON，发送 `{id,action,...}`，返回 `{id,ok:true,data}` 或 `{id,ok:false,error:<稳定码>}`，原样回显请求 ID。网关随私有 stdin EOF 或 `stop` 退出。

| 操作 | 参数及效果 |
| --- | --- |
| `sessions` / `workspaces` | 列本机已有会话 `{sessions:[{id,title}]}` 或已登记工作区 `{workspaces:[{id,name}]}` |
| `create` | `workspace_id`，以请求 UUID 创建后台会话，返回 `{session_id}` |
| `pair` | 返回 `base_url`、`pairing_token`、`protocol_version`、`desktop_name`、`expires_at`、Base64 `certificate_der`。公网模式另返回 `relay_room` 与 `relay_token` |
| `devices` | 返回设备及 `grants:[{session_id,can_send}]`、`create_workspace_id` |
| `grant` | `device_id`、`session_id`、`send`，添加或更新该会话授权，不替换其他会话 |
| `unshare` / `revoke` | `device_id`；`unshare` 可附 `session_id` 只收回该会话，否则收回全部聊天授权；`revoke` 撤销设备身份及全部权限 |
| `grant_create` / `revoke_create` | `device_id`；授权还需唯一一个 `workspace_id`，撤回不删除聊天 |

## 手机协议和复连

- `GET /mobile/health`、`POST /mobile/pair/claim` 和 WSS `/mobile/ws` 使用既有直连协议 `mobile-gateway.v1`。MuseTerm 短码只带证书 SHA-256；Android 在 TLS 握手中验证服务端证书指纹后才信任它，不需要网关新增 HTTP 接口。快照仅含已授权会话及当前选中的语义消息；`can_send` 表示当前会话是否有发送权，`can_create` 表示是否可新建。即使尚未共享任何会话，也会如实返回只读空快照。
- `session.select` 只接受已授权会话，各连接独立选择。恢复连接时保留该设备当前那一条会话，历史与状态来自 Daemon 权威投影。
- `message.send` 必须带稳定的 UUID 请求 ID 和明确的会话 ID，payload 只有 `{text}`。正文原样提交，只依据宿主既有的目标约定执行；附件、配置、审批和队列编辑都不接受。
- 宿主受理后在 `ack` 里回 `status:"accepted"`、`request_id`、`turn_id` 与 `turn_status`。WebSocket 发送成功不代表受理。结果未知或断线后，手机只查询 `request.status {request_id, operation?}`：`accepted` 表示已受理（可带会话、Turn 和状态），`unknown` 表示无法确认，`rejected` 表示拒绝。不会用同一或新的 ID 自动重送，也不会自动再次新建。
- `session.create` 没有会话 ID，也不接受 payload。网关按设备与请求 UUID 派生固定的托管会话 ID，交由 Runtime 的 `session.create_registered` 在获准工作区执行。ACK 丢失时重连后用 `request.status {request_id, operation:"session.create"}` 对账，返回已提交的会话重新选择；不重复创建。新会话默认只读，发送需另行授权；Mac 收回新建权后，未完成对账的旧请求也不会因为重新授权而恢复分享。
- 明确拒绝或已撤销分享的请求会释放新建名额，但同一配对内仍保留该请求 ID，防止重放。单台设备最多保留 64 条活跃新建记录、4,096 个已受理请求 ID（含历史记录）；达到限额时快照的 `can_create` 为 `false`，配对历史上限需重新配对才能重置。
- 不支持的手机命令（含审批、停止、配置、附件、队列）返回 `unsupported_command`。审批与提问留在 Mac 原界面。

## 专属空间（mobile-control）

- MuseTerm 的移动端接入默认让 `willdeep mobile-control --state-dir <目录> --mcp-helper <可执行文件>` 准备这台 Mac 的专属空间。`--state-dir` 是该入口专属的 Runtime home，必须是当前用户所有的 0700 目录，文件为 0600，且不能与普通 `$WILLDEEP_HOME` 重叠或包含无关文件；同一目录只允许一个实例。`--mcp-helper` 是本机 MuseTerm 专用 MCP 可执行文件的绝对路径，测试可用合成 helper。
- 该入口不连接、启动、升级或重启普通 WillDeep Daemon，也不读取普通配置中的项目、会话、插件或 MCP 设置。模型连接只复用显式选定（或唯一）的 Provider；端点不是回环地址时必须是 HTTPS。专属对话只存在 `--state-dir` 下，普通 WillDeep 的 TUI、Web、Desktop 与公网房间都列不到。
- 首次认领成功后幂等准备一个空白对话；同一手机重连或重新认领不会增加对话。手机可继续 `session.create` 新建对话，并可直接 `message.send`，发送仅支持纯文本。`sessions`、`workspaces` 管理操作只返回专属对话，`workspaces` 恒为空。撤销设备会立即结束其进行中的模型轮次并关闭连接；进程退出时关闭全部轮次。
- 专属会话只连接一个受限 stdio MCP helper，允许列表仅 `list_tabs`、`get_agent_state` 和 `bind_agent`。发现阶段丢弃其他工具，调用阶段按字面名复核；不提供通用 MCP 请求、工具别名或反向宿主请求。模型即使伪造 Shell、文件、插件或额外 MCP 工具名，也会在执行前被拒绝。
- 传输与认领沿用本文的 `mobile-gateway.v1`、五分钟一次性认领、`MTR1:` 配对码和公网 WSS 中继。专属快照增加 `museterm_control:true`，并继续提供 `museterm_lan:true`、`active_session_id`、`sessions`、`can_send` 与 `can_create`；`mobile-lan` 与 `mobile-public` 的协议和权限保持不变。

## 公网传输

- 公网网关主动连接 `wss://j.niuwoai.com/ws/broadcast/<relay_room>`。`relay_room` 为 `mtr-` 加 32 位小写十六进制，`relay_token` 为 32 个随机字节的无填充 Base64url，只用于外层 WebSocket 的 `Authorization: Bearer` 头。房间和路由凭据随公网网关进程生成，重新签发配对码只替换内层认领码。`--relay-origin` 接受固定 WSS 源，或供本机联调的 `ws://127.0.0.1:<port>`。
- 外层使用 `museterm.pilot-tls.v1` 文本 JSON。所有帧带 `protocol`、`sender`（`host` 或 `phone`）、`pipe`（手机生成的 UUID）和 `kind`。手机发 `open`，宿主接入回环网关后回 `ready`。同一连接重复 `open` 可重发 `ready`，已结束的 UUID 不再接入。两端以 `data` 发送 `seq` 和无填充标准 Base64 `tls`，每片最多 8192 字节，两个方向各从零开始。`close` 带下一序号。乱序、重复数据和超限结束对应 TLS 流，重连生成新 UUID 并重新握手。
- 同一外层连接最多同时转发 16 条内层流。队列和帧均有上限，单房间整个生命周期最多接受 4096 个连接 UUID。内层流空闲 120 秒关闭，外层 WebSocket 每 10 秒发送 Ping。握手超时或外层连接断开时，网关退出。私有管理管道关闭或收到 `stop` 时会尝试发送各条流的关闭帧，并关闭外层连接。
- 公网配对码使用 `MTR1:` 加 Base45 编码的 116 字节，依次为 16 字节房间 ID、32 字节路由凭据、32 字节认领码、32 字节证书 DER 的 SHA-256 和 4 字节大端 Unix 秒截止时间。Android 从房间 ID 恢复路由，固定内层 TLS 校验名 `127.0.0.1`。认领与设备令牌只经内层 TLS 发送。

## 安全边界

- 绑定地址启动时即校验为回环或私有地址；网络入口按同网段进一步限制。认证之外没有「本机就放行」的旁路，每个手机命令都按当前设备记录复核会话、发送租约与新建权限。
- 不记录正文、配对码或 bearer 明文，也不写入任何日志。控制面错误只返回稳定分类。
- 证书、配对码、设备 bearer 的生命周期都绑定这次网关进程。
