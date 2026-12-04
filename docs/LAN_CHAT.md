# MuseTerm 同网后台聊天接续（0.172.0-rc1）

在 MuseTerm 的「移动端接入」开启网关后，可以用 WillDeep Android 接回 Mac 上的 **WillDeep Daemon 会话**。在 Mac 上创建或选择会话，不需要任何终端标签。手机可以在获权会话里查看历史，另获授权后发送首条消息或续聊。若宿主也授予该设备新建权限，手机可在指定的已登记工作区新建独立会话；新建不会发送消息，也不会自动取得发送权。

## 进程与权限

- MuseTerm 默认不启动网关。用户显式启用时，MuseTerm 用选定的二进制运行 `willdeep mobile-lan --bind <私有IPv4:端口>`。端口 `0` 由系统分配。网关只配合声明 `session.create_registered` 的已运行且健康的 Daemon。它不替用户启动、升级、替换或重启 Daemon。未运行时由 Mac 显式启动，工作区未登记时先在 WillDeep 本地登记。
- 网络只监听明确选定的 RFC1918 IPv4，同网首版限同一个 `/24`；回环入口仅供本机验证。二维码把网关的临时 TLS 证书与两分钟一次性认领码交给手机。Android 只把该证书用于本次配对并保留主机名校验，不回落系统 CA、明文或中继。
- 配对设备有独立 bearer，服务端只保留摘要，最长 12 小时；进程退出令凭据与授权立即失效。配对本身不共享会话、不允许新建。Mac 可逐设备授权查看多条指定会话，再逐会话授予 15 分钟发送权；也可独立授予某一已登记工作区的新建权。不发工作区路径、Runtime Token、Provider API Key、环境变量、审批材料、工具输出、原始 PTY 或附件。
- 收回新建权只关闭新建，不删除已创建的会话或既有的聊天授权。收回会话或设备会拒绝后续命令并清除对应快照；设备撤销会关闭其连接。准入和撤销串行处理，已经受理的后台工作不受撤销影响。旧聊天会话仍留在原 Daemon。

## 本机管理

网关 stdout 首行 `{"type":"ready","base_url":"https://<ip>:<port>"}`。随后 stdin/stdout 交换 NDJSON，发送 `{id,action,...}`，返回 `{id,ok:true,data}` 或 `{id,ok:false,error:<稳定码>}`，原样回显请求 ID。网关随私有 stdin EOF 或 `stop` 退出。

| 操作 | 参数及效果 |
| --- | --- |
| `sessions` / `workspaces` | 列本机已有会话 `{sessions:[{id,title}]}` 或已登记工作区 `{workspaces:[{id,name}]}` |
| `create` | `workspace_id`，以请求 UUID 创建后台会话，返回 `{session_id}` |
| `pair` | 返回 `base_url`、`pairing_token`、`protocol_version`、`desktop_name`、`expires_at`、Base64 `certificate_der` |
| `devices` | 返回设备及 `grants:[{session_id,can_send}]`、`create_workspace_id` |
| `grant` | `device_id`、`session_id`、`send`，添加或更新该会话授权，不替换其他会话 |
| `unshare` / `revoke` | `device_id`；`unshare` 可附 `session_id` 只收回该会话，否则收回全部聊天授权；`revoke` 撤销设备身份及全部权限 |
| `grant_create` / `revoke_create` | `device_id`；授权还需唯一一个 `workspace_id`，撤回不删除聊天 |

## 手机协议和复连

- `GET /mobile/health`、`POST /mobile/pair/claim` 和 WSS `/mobile/ws` 使用既有直连协议 `mobile-gateway.v1`。快照仅含已授权会话及当前选中的语义消息；`can_send` 表示当前会话是否有发送权，`can_create` 表示是否可新建。即使尚未共享任何会话，也会如实返回只读空快照。
- `session.select` 只接受已授权会话，各连接独立选择。恢复连接时保留该设备当前那一条会话，历史与状态来自 Daemon 权威投影。
- `message.send` 必须带稳定的 UUID 请求 ID 和明确的会话 ID，payload 只有 `{text}`。正文原样提交，只依据宿主既有的目标约定执行；附件、配置、审批和队列编辑都不接受。
- 宿主受理后在 `ack` 里回 `status:"accepted"`、`request_id`、`turn_id` 与 `turn_status`。WebSocket 发送成功不代表受理。结果未知或断线后，手机只查询 `request.status {request_id, operation?}`：`accepted` 表示已受理（可带会话、Turn 和状态），`unknown` 表示无法确认，`rejected` 表示拒绝。不会用同一或新的 ID 自动重送，也不会自动再次新建。
- `session.create` 没有会话 ID，也不接受 payload。网关按设备与请求 UUID 派生固定的托管会话 ID，交由 Runtime 的 `session.create_registered` 在获准工作区执行。ACK 丢失时重连后用 `request.status {request_id, operation:"session.create"}` 对账，返回已提交的会话重新选择；不重复创建。新会话默认只读，发送需另行授权；Mac 收回新建权后，未完成对账的旧请求也不会因为重新授权而恢复分享。
- 明确拒绝或已撤销分享的请求会释放新建名额，但同一配对内仍保留该请求 ID，防止重放。单台设备最多保留 64 条活跃新建记录、4,096 个已受理请求 ID（含历史记录）；达到限额时快照的 `can_create` 为 `false`，配对历史上限需重新配对才能重置。
- 不支持的手机命令（含审批、停止、配置、附件、队列）返回 `unsupported_command`。审批与提问留在 Mac 原界面。

## 安全边界

- 绑定地址启动时即校验为回环或私有地址；网络入口按同网段进一步限制。认证之外没有「本机就放行」的旁路，每个手机命令都按当前设备记录复核会话、发送租约与新建权限。
- 不记录正文、配对码或 bearer 明文，也不写入任何日志。控制面错误只返回稳定分类。
- 证书、配对码、设备 bearer 的生命周期都绑定这次网关进程。
