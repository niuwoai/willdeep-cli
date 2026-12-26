import type { Language } from "./i18n";

const zhCN = {
  runtimeDescription: "查看运行记录，找到需要处理的会话。",
  sources: { shared: "共享安装", "codex-cache": "Codex 缓存", draft: "插件草稿" },
  title: "安装或升级插件", zip: "选择 ZIP 安装", or: "或", github: "GitHub 仓库或 ZIP 地址", submit: "安装", pending: "正在安装…",
  hint: "支持 64 MiB 以内的 ZIP、GitHub 仓库和发布包链接。相同 ID 的插件会自动更新，也可覆盖内置版本。",
  localOnly: "请在本机 Web 或桌面端安装和升级插件。", review: "请核对权限后批准插件。", show: "查看插件",
  builtin: "内置", override: "已覆盖内置版本", restore: "恢复内置版本", restoreConfirm: "确认恢复", restoreHint: "将移除覆盖包。恢复后请重新审批权限。",
  actions: { installed: "已安装", upgraded: "已升级", replaced: "已替换", unchanged: "当前已安装此版本" },
  listFailed: "插件列表加载失败，请刷新后再操作。",
  errors: {
    plugin_manifest_missing: "找不到 .codex-plugin/plugin.json，请选择已打包的插件。", plugin_multiple_packages: "ZIP 中包含多个插件，请每次安装一个。", incompatible: "插件需要更高版本的 WillDeep，请先升级应用。",
    invalid_package: "无法识别插件包，请检查 ZIP 文件和插件清单。", invalid_url: "请输入 GitHub 仓库名（owner/repo）或有效的 GitHub HTTPS 地址。",
    download_failed: "无法下载插件。请检查仓库是否公开、链接是否有效，或改用 ZIP 安装。", downgrade: "已安装更高版本，请选择相同或更新的版本。",
    forbidden: "当前连接没有安装权限，请在本机打开插件中心。", too_large: "插件包过大。ZIP 文件最大为 64 MiB，并且解压后也有大小限制。",
    conflict: "插件状态已变化，请刷新后重试。", internal: "安装未完成，请检查插件列表后重试。",
  },
};

const en: typeof zhCN = {
  runtimeDescription: "Review runtime activity and find conversations that need attention.",
  sources: { shared: "Shared installation", "codex-cache": "Codex cache", draft: "Plugin draft" },
  title: "Install or update a plugin", zip: "Install from ZIP", or: "or", github: "GitHub repository or ZIP URL", submit: "Install", pending: "Installing…",
  hint: "Use a ZIP up to 64 MiB, a GitHub repository or a release ZIP link. Matching plugin IDs update automatically, including built-in plugins.",
  localOnly: "Install and update plugins in the local web or desktop app.", review: "Review the permissions before approving the plugin.", show: "View plugin",
  builtin: "Built-in", override: "Built-in overridden", restore: "Restore built-in version", restoreConfirm: "Confirm restore", restoreHint: "This removes the override. Review permissions again after restoring.",
  actions: { installed: "Installed", upgraded: "Updated", replaced: "Replaced", unchanged: "Already installed" },
  listFailed: "Plugin list unavailable. Refresh before continuing.",
  errors: {
    plugin_manifest_missing: "Missing .codex-plugin/plugin.json. Choose a packaged plugin.", plugin_multiple_packages: "This ZIP contains multiple plugins. Install one at a time.", incompatible: "Update WillDeep before installing this plugin.",
    invalid_package: "Could not read the plugin. Check the ZIP and plugin manifest.", invalid_url: "Enter owner/repo or a valid GitHub HTTPS URL.",
    download_failed: "Download failed. Check the public repository or link, or install from a ZIP instead.", downgrade: "A newer version is installed. Choose the same version or a newer one.",
    forbidden: "Installation is unavailable over this connection. Open the local plugin center.", too_large: "The package exceeds the size limit. ZIPs must be at most 64 MiB and fit within extraction limits.",
    conflict: "Plugin state changed. Refresh and try again.", internal: "Installation did not complete. Check the plugin list before retrying.",
  },
};

const ja: typeof zhCN = {
  runtimeDescription: "実行履歴を確認し、対応が必要な会話を探します。",
  sources: { shared: "共有インストール", "codex-cache": "Codex キャッシュ", draft: "プラグインの下書き" },
  title: "プラグインのインストールと更新", zip: "ZIP からインストール", or: "または", github: "GitHub リポジトリまたは ZIP の URL", submit: "インストール", pending: "インストール中…",
  hint: "64 MiB 以下の ZIP、GitHub リポジトリ、リリース ZIP のリンクを使用できます。同じ ID のプラグインは内蔵版も含めて自動更新されます。",
  localOnly: "インストールや更新はローカルの Web 版またはデスクトップ版で行ってください。", review: "権限を確認してから承認してください。", show: "プラグインを表示",
  builtin: "内蔵", override: "内蔵版を上書き中", restore: "内蔵版に戻す", restoreConfirm: "復元を確認", restoreHint: "上書きしたパッケージを削除します。復元後に権限を再承認してください。",
  actions: { installed: "インストール済み", upgraded: "更新済み", replaced: "置換済み", unchanged: "すでにインストール済み" },
  listFailed: "プラグイン一覧を読み込めません。再読み込みしてください。",
  errors: {
    plugin_manifest_missing: ".codex-plugin/plugin.json が見つかりません。パッケージ化されたプラグインを選択してください。", plugin_multiple_packages: "ZIP に複数のプラグインがあります。1 つずつインストールしてください。", incompatible: "先に WillDeep を更新してください。",
    invalid_package: "ZIP とプラグインのマニフェストを確認してください。", invalid_url: "owner/repo または有効な GitHub の HTTPS URL を入力してください。",
    download_failed: "ダウンロードできません。公開リポジトリとリンクを確認するか、ZIP からインストールしてください。", downgrade: "新しいバージョンがインストールされています。同じバージョンかそれ以降を選択してください。",
    forbidden: "この接続ではインストールできません。ローカルでプラグインセンターを開いてください。", too_large: "容量制限を超えています。ZIP は最大 64 MiB で、展開後のサイズにも制限があります。",
    conflict: "プラグインの状態が変わりました。再読み込みしてからお試しください。", internal: "インストールが完了していません。一覧を確認してから再試行してください。",
  },
};

export const pluginInstallMessages: Record<Language, typeof zhCN> = { "zh-CN": zhCN, en, ja };
