# WillDeep Desktop

桌面端和浏览器共用仓库的 React 工作台。Mac 内测包随附同版 Rust Runtime，连接已有兼容 Runtime 或启动本机实例。运行桌面时，本机 Runtime 会保持连接。桌面退出后，已提交的任务仍由 Runtime 管理。

## 构建 Mac 安装包

在 macOS 上准备 Xcode 命令行工具、Rust、Node.js 和 Yarn。默认构建 Apple Silicon 与 Intel 通用包，因此需要两个 Rust 编译目标。

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
yarn --cwd web install --frozen-lockfile
yarn --cwd desktop install --frozen-lockfile
yarn --cwd desktop bundle
```

安装包生成在仓库的 `.build/desktop/`，命令会打印文件路径与 SHA-256。只构建本机 Apple Silicon 调试包可用 `yarn --cwd desktop bundle --target aarch64-apple-darwin`。内测包使用本地临时签名。公开分发使用 `yarn --cwd desktop bundle --sign`，由 Developer ID 签名应用、内置 Runtime 和 DMG。默认复用钥匙串中的 `willdeep-desktop-notary` 公证配置。若通过环境变量配置 Apple 公证身份，需同时设置 `APPLE_NOTARY_APPLE_ID`、`APPLE_NOTARY_TEAM_ID` 和 `APPLE_NOTARY_APP_PASSWORD`。存在同名证书时用 `WILLDEEP_DEVELOPER_ID` 指定发行证书指纹。发布使用票据装订验证后的 DMG 和脚本最后打印的 SHA-256。

Windows 使用 WebView2 与本地命名管道，Linux 使用 WebKitGTK 与 Unix Socket。构建入口可在目标系统运行，分别采用 NSIS 和 DEB。平台依赖与工具链见 [Tauri 构建要求](https://v2.tauri.app/start/prerequisites/)。正式版标签会在 GitHub Actions 里构建 Windows x64 安装包和 Linux amd64 的 DEB；rc 标签不构建这两份。

## 使用与验证

从 Finder 或 Dock 启动时，桌面端为后台服务保留原有绝对 PATH 目录及顺序，再补入 `/opt/homebrew/bin` 与 `/usr/local/bin`。无需修改全局环境变量或加载 shell 配置。已运行的旧 Runtime 需完成版本交接后才会生效。可在「GitHub 自动化」选择项目并点击「环境诊断」检查实际后台环境。

桌面更新重启后会检查当前连接的 Runtime。协议兼容且后台版本较低时，独立进程等待任务完成，再请求安全交接。等待审批、回答或 GitHub 自动化结束期间仍使用原服务。可通过侧栏查看桌面与 Runtime 的版本，或用 `willdeep daemon status` 查看运行中的服务。已运行的更高版本不会被降级。

从「文件」菜单或项目栏打开目录，新会话沿用工作区的模型和权限配置。顶部文件图标打开右侧改动面板，选择文件查看 Diff。关窗后可从桌面或 CLI 进入同一个 Runtime 会话。桌面侧栏显示应用与当前连接的 Runtime 版本。

运行 `ruby desktop/verify.rb <应用内的 willdeep 可执行文件>` 可用隔离 Runtime 和本地模拟模型复测鉴权、重连、审批和 Diff。报告写入 `.build/desktop/verification/`。

运行 `ruby desktop/scripts/verify_runtime_handoff.rb <旧版 willdeep 路径> <新版 willdeep 路径>` 验证跨版本交接。两个二进制都需内嵌 Web 资源。脚本使用隔离目录和本地模拟模型，验证空闲升级、执行中延迟、审批续接以及历史回读，在同一报告目录生成 `handoff.json` 与 `handoff.md`。

## 自动更新（Tauri Updater + `some.im`）

WillDeep Desktop 使用 Tauri 2 官方 `tauri-plugin-updater`（支持 macOS / Windows / Linux），默认指向 `some.im` 的独立频道 `app_id=willdeep-desktop`（与 Xedit 的 `app_id=willdeep` 隔离）：

```text
https://some.im/api/v1/public/app-updates/tauri.json?app_id=willdeep-desktop&platform={{target}}-{{arch}}&channel=stable&current_version={{current_version}}
```

1. **生成签名密钥对**（私钥只留在发布机/CI Secret，绝不提交仓库）：
   ```sh
   yarn --cwd desktop tauri signer generate -w ~/.tauri/willdeep-desktop.key
   ```
   将生成的公钥内容填入 `desktop/tauri.conf.json` 的 `plugins.updater.pubkey`（或在构建时通过 `WILLDEEP_UPDATER_PUBKEY` 注入）。
2. **构建带更新签名的发布产物**：
   ```sh
   export TAURI_SIGNING_PRIVATE_KEY_PATH=~/.tauri/willdeep-desktop.key
   yarn --cwd desktop bundle --sign --updater
   ```
   macOS 会在 Developer ID 签名与公证装订后生成 `.app.tar.gz` 与 `.app.tar.gz.sig`；Windows / Linux 也会产出对应的签名更新包。
   macOS 打包时会排除 AppleDouble 文件并检查原始 tar 目录，再将版本号绑定到签名。不要使用默认的 macOS tar 命令重新压缩已签名的更新包。可运行 `ruby desktop/scripts/test_mac_update_archive.rb` 检查打包流程。
3. **生成更新清单**：
   ```sh
   ruby desktop/scripts/build_update_manifest.rb \
     --version 0.200.0 \
     --notes "Release notes" \
     --format someim-admin \
     --platform darwin-aarch64=https://.../WillDeep-Desktop-0.200.0-macOS-universal.app.tar.gz:.build/desktop/WillDeep-Desktop-0.200.0-macOS-universal.app.tar.gz.sig:.build/desktop/WillDeep-Desktop-0.200.0-macOS-universal.app.tar.gz
   ```
   `--format tauri-static` 可输出标准 Tauri `latest.json`（用于静态托管），`--format someim-admin` 输出与 `some.im` `/admin/app-updates` 对齐的发布记录。

架构、功能范围和跨平台验收路径见[桌面版规划](../docs/product/desktop.md)。
