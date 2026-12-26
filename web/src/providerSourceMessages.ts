export const providerSourceMessages = {
  "zh-CN": {
    current: "当前会话", default: "默认模型", providers: "所有模型服务",
    gateway: "由本机网关管理，无需在此填写云端密钥。",
    environment: "来自环境变量。在启动 WillDeep 的环境中修改，重启后生效。",
    inline: "来自配置文件。可在对话顶部的「服务密钥」中迁移到本地密钥库。",
    vault: "已存入本地密钥库。在对话顶部的「服务密钥」中管理。",
    missing: "尚未保存密钥。请在对话顶部的「服务密钥」中添加。",
    unknown: "无法确认密钥来源。",
  },
  en: {
    current: "Current chat", default: "Default model", providers: "All providers",
    gateway: "Managed by the local gateway. No cloud key is needed here.",
    environment: "From an environment variable. Update the launch environment and restart WillDeep.",
    inline: "From the config file. Move it to the local vault in Service credentials above the chat.",
    vault: "Saved in the local vault. Manage it in Service credentials above the chat.",
    missing: "No saved key. Add one in Service credentials above the chat.",
    unknown: "Could not determine the credential source.",
  },
  ja: {
    current: "現在の会話", default: "既定のモデル", providers: "すべてのプロバイダー",
    gateway: "ローカルゲートウェイが管理します。クラウドキーの入力は不要です。",
    environment: "環境変数を使用します。起動環境で変更し、WillDeep を再起動してください。",
    inline: "設定ファイルから取得します。会話上部のサービスの認証情報から保管庫に移行できます。",
    vault: "ローカル保管庫に保存済みです。会話上部のサービスの認証情報で管理できます。",
    missing: "キーは未保存です。会話上部のサービスの認証情報から追加してください。",
    unknown: "キーの取得元を確認できません。",
  },
};
