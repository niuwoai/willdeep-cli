# 首次使用：在 WebApp 配置 Provider

首次在交互终端运行 `willdeep`，且尚无可用的 Provider 配置或环境变量时，
CLI 自动在本机回环地址启动 WebApp 并显示内置快速设置；左下角的「配置」入口也可以随时打开完整配置工作台。
用户添加 Provider 和模型并保存为默认配置后，终端自动继续。
也可用 `willdeep --onboarding` 再次打开引导；`willdeep --web` 在全新环境同样输出配置链接。
无桌面浏览器或浏览器启动失败时，手动访问终端打印的 URL；SSH 用户可转发该端口。
非交互式运行不会打开浏览器或弹交互提示。

1. 在快速设置中新增 Provider，填写 API Base、API Key
   （或 API Key 环境变量名）、模型与协议，并选择默认 Provider。
   支持保留厂商自定义路径前缀（如 `/v3/`、`/api/v3`、`/api/paas/v4`），不会强行拼接 `/v1`；
   前后端字段校验失败会在对应输入框下方高亮提示并自动聚焦，且不回显已输入的密钥。
2. 左下角「配置」入口包含完整配置工作台：schema 表单与快照、变更预览/应用、校验、备份/恢复、模板生成、Provider 模型列表（同样保留自定义路径前缀，仅根路径按需补 `/v1`），以及 Provider、MCP 服务和子代理集合管理。
3. 点击保存。宿主在回环监听上同时兼容桌面端 / Safari WebKit 带 `Referrer-Policy: no-referrer` 时发送的 `Origin: null` + `Sec-Fetch-Site: same-origin` + `X-WillDeep-Credentials: 1` 组合（跨站或缺失同源标记的请求仍一律拦截），并将密钥仅加密存入本地密钥库而不落明文到 `config.toml`。保存后宿主检查配置能否解析出默认 Provider 的地址、
   凭据和模型；此检查不调用模型，不验证账户余额或服务端认证是否成功。
4. 保存后 CLI 自动重新读取配置，继续进入终端 TUI，无需退出或重新启动。
   配置 WebApp 在本次 CLI 进程存活期间继续可用，退出 CLI 后关闭；等待期间可按 Ctrl+C 取消。
   显式运行 `willdeep --web` 时仍使用前台 Web 模式。

完整配置工作台复用随 CLI 内置的 `willdeep-config` 配置引擎，但不要求用户在插件中心启用插件。
校验、备份/恢复和模型列表功能需要 Ruby；macOS 使用系统 Ruby，Linux 可安装 Ruby。
快速 Provider 设置由 Rust Web API 提供，不依赖 Ruby；缺少 Ruby 时仍可先配置一个默认模型。
无法使用浏览器时运行 `willdeep --onboarding`，选择 **3) 终端手动配置**（逐项校验 API Base、模型名与 API Key，并给出明确字段级错误提示）。
原 some.im 浏览器登录保留在选项 2。

插件操作的是宿主的实际配置文件（包含 `--config` 和 `WILLDEEP_HOME`），备份写入
当前 WillDeep home 的 `plugin-data/willdeep-config/backups`。输入和输出均不在引导里回显密钥。
已通过环境变量配置的 CLI 用户直接启动，不重复进入引导；引导中的「稍后配置」只隐藏当前页面提示。

## Docker 全新空白环境回归验证

仓库内置了可重复执行的 Docker 全新空白环境验证流程，用于在无已有 `config.toml` 与无 Provider 环境变量的隔离容器中验证首次配置完整链路：

```bash
scripts/verify_fresh_setup_docker.sh
```

从 Git 工作树运行，需 Docker、Ruby 和已构建的 Web 资源（缺少时脚本会执行 Yarn 构建）。构建程序时仅复制 Git 索引中的源码、合约和示例等必要资源，新增文件请先暂存。可设置 `LINUX_WILLDEEP_BIN` 指向预编译的 Linux 程序。测试容器不挂载宿主目录，使用非特权用户访问容器内回环服务。

镜像定义在 `scripts/docker/fresh-setup.Dockerfile`，容器内验证脚本为 `scripts/docker/verify_fresh_setup_inside.py`（默认断网 `--network none` 执行），覆盖：

- 全新空白目录启动 `willdeep --web`，验证初始 `GET /api/setup` 返回 `ready: false`；
- 验证跨站 `Origin: null` 仍返回 HTTP 403，WebKit 同源 `Origin: null` + `Sec-Fetch-Site: same-origin` + `X-WillDeep-Credentials: 1` 正常通过；
- 验证字段校验失败返回结构化 `field` / `code` 且不回显密钥；
- 验证保存带 `/api/v3/` 前缀的 HTTPS Provider 后，密钥仅存加密库（`credentials/vault.enc`）、`config.toml` 无明文密钥、`GET /api/setup` 转为 `ready: true` 且 `willdeep config check` 通过；
- 验证 `willdeep provider add` 与 `willdeep provider models` 对 `/v3/`、`/api/paas/v4` 保留原路径前缀，并向容器内隔离的本地 Mock `/v3/models` 上游完成连通性验证。
