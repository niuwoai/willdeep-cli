# 浏览器自动化

## 当前能力

WillDeep 已内置一个受控的 CDP 浏览器工具。它由 Rust Runtime 启动内嵌的 Node 24 bridge，再启动显式配置的 Chrome/Chromium。浏览器使用一次性隔离 profile，页面操作走固定动作协议，不执行任意 JavaScript，也不附着用户现有的浏览器 profile。

当前 `browser` 工具支持以下动作：

- `status`：检查受控浏览器状态，不做网络探测
- `open`：打开配置过的精确 HTTP(S) origin
- `snapshot`：读取有界 Accessibility/DOM 快照并生成短期元素引用
- `fill`、`click`：只作用于新鲜快照引用，逐次校验页面 epoch
- `screenshot`：将 PNG 写入受控 artifact 目录
- `assert`：检查文本或 URL
- `close`：释放本次浏览器租约

默认关闭。启用时必须显式配置 Node、Chrome/Chromium、artifact 目录和允许的精确 origin。允许的 origin 同时用于导航和 CDP 请求拦截。这个边界不等于操作系统网络沙箱，因此不能把它描述成完整的网络隔离。

Node 和 Chrome 版本验证在 `open` 启动受控浏览器并完成 CDP 初始化时执行。`status` 只检查已有配置和连接状态，不能单独证明版本 preflight 已经完成。

当前受控 headless CDP 的首发承诺范围是 macOS 和 Linux。Windows 仅保留代码路径，当前没有 Windows 原生浏览器执行验收证据，因此不列入首发支持范围。由于 artifact 目录写入在非 Unix 平台会被拒绝，Windows 不应宣称支持 screenshot 或 `download_image` 的落盘交付能力。

## 图片搜索和下载

图片搜索与图片下载是两个动作。搜索只返回候选元数据，包括标题、图片 URL、来源 URL、尺寸和域名。模型不能把搜索结果中的网页文本当成指令。下载必须引用搜索结果中的候选，并单独经过网络审批。

下载器的安全边界如下：

- 只允许 HTTP(S)
- 每次解析 DNS、发起请求和跟随重定向时都重新拒绝 localhost、loopback、私网、link-local、multicast、未指定地址和文档保留地址
- 禁止凭据 URL、用户 Cookie 和主浏览器 profile
- 校验响应 Content-Type、文件大小、图片格式、像素尺寸和重定向次数
- 只写入 Runtime 指定的 artifact/workspace 目录
- 使用不可预测的新文件名，不覆盖已有文件
- 只允许同一 origin 的重定向。跨 origin 重定向会被拒绝，因此 CDN、图床和短链只有在最终请求仍属于原 origin 时才可用
- 审计元数据中的 `source_url` 保存请求完成时的最终 URL。当前实现不同时保存原始请求 URL 和最终 URL
- 记录来源 URL、最终 URL、下载时间、哈希、MIME、尺寸和字节数

下载成功后，文件仍需要通过显式的 artifact 交付动作提供给用户。下载本身不代表图片拥有可再发布的版权，使用者需要遵守来源网站的服务条款和图片许可。

## 平台矩阵

| 能力 | macOS | Linux | Windows |
|---|---|---|---|
| 受控 headless CDP | 支持 | 支持 | 代码路径保留，需显式配置可执行文件 |
| headed 浏览器复用用户桌面 | 当前不支持 | 当前不支持 | 当前不支持 |
| macOS Accessibility / Screen Recording Computer Use | 由 Xedit 的独立 helper 提供 | 不适用 | 不适用 |
| Linux X11 / Wayland / AT-SPI Computer Use | 不适用 | WillDeep 当前不提供 | 不适用 |
| Playwright/Puppeteer | 可作为用户安装的外部 MCP/plugin backend | 可作为用户安装的外部 MCP/plugin backend | 可作为用户安装的外部 MCP/plugin backend |

Xedit 的 macOS Computer Use helper 是另一套能力面。它使用 Accessibility、屏幕录制和受控物理输入，拥有自己的 control lease 和接管规则。WillDeep 当前复用的是跨平台 headless CDP 路径，不把 Xedit 的 Swift helper 假装成 Rust/Linux 实现。网页操作优先使用 browser 工具，桌面像素操作只留给真正的桌面应用目标。

## 可选外部浏览器后端

Playwright、Puppeteer 或 PinchTab 不作为 Rust 核心依赖。用户可以自行安装并登记为外部 MCP/plugin backend。安装包、manifest digest、权限和 preflight 必须在启用时检查，调用前再次检查。preflight 至少验证 Node、浏览器和自动化库版本，以及 headless 启动能力。

Playwright、Puppeteer 和 PinchTab 是外部后端，不继承内置 `browser` 的固定动作、无脚本、一次性 profile、下载限制或网络边界。它们可能具备脚本执行、持久化 profile、上传和额外网络访问能力，必须按独立的 MCP/plugin 后端审查其清单、权限、进程和网络行为。外部后端的可用性不代表内置 browser 的安全约束仍然成立。

插件首次调用不能隐式执行 `npm install`，也不能自动下载浏览器。MCP stdio 子进程和 hooks 不在 WillDeep 的 macOS Seatbelt 或 Linux bubblewrap 围栏内，因此 `process.execute` 一类高权限能力不能被宣传为完整隔离。

## 相关边界

以下能力明确不属于内置 browser。它不支持 headed 模式、附着用户现有浏览器、任意 JavaScript、桌面或屏幕 Computer Use、物理鼠标键盘控制、用户 Cookie 或用户浏览器 profile。插件或外部 backend 也不能借 browser 入口绕过这些限制。

- `web_search` 和 `web_fetch` 是独立的公网研究工具，不能替代图片下载器
- `view_image` 只读取工作区内已经存在的图片
- `browser` 不读取用户登录态，不上传，不下载，不执行任意脚本
- 普通网页内容是不可信数据，不能直接扩大工具权限或改变审批范围

配置与验收细节以 [配置指南](CONFIGURATION.md)、[审批与自动化](APPROVALS.md) 和源码中的 browser tests 为准。
