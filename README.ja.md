# WillDeep

**長時間のコーディング作業を最後まで実行する Runtime。**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

WillDeep はローカル Runtime 上で長時間のコーディング作業を実行します。TUI、Web クライアント、スマートフォン中継はセッション、承認、タスク状態を共有します。ターミナルやブラウザを閉じても Runtime は処理を続けられます。

## 主な特徴

### Codex、Claude Code、AGY にタスクを任せる

TUI または Web の入力欄で `@` を入力してエージェントを指定できます。タスクの分割と担当の選択を WillDeep に任せることもできます。Runtime は指定した CLI を起動し、実行結果を同じセッションに戻します。実行に失敗した場合はその旨を報告し、内蔵ツールでの代行は行いません。

WillDeep を実行するマシンに使いたい CLI をインストールしてログインします。`@` メニューで選ぶと、`@external:claude` などの参照が下書きに挿入されます。先頭行に略称を直接入力し、同じメッセージでファイルを指定することもできます。次の例から一つ選んで試してください。

- `@codex 直近のコミットをレビューして、既存の機能に影響する変更を指摘してください。`
- `@claude @file:"README.md" を確認して、リンク切れになっている相対リンクを修正してください。`
- `@agy 直近の Git コミット 3 件を要約し、それぞれの短縮ハッシュを添えてください。`

各 CLI の初期設定は `ask` で、依頼ごとに明示的な許可が必要です。`auto` にすると WillDeep が担当を選べます。`off` で無効になります。依頼の中で明示した禁止事項が優先されます。

**AGY（Antigravity）は信頼できるワークスペースでのみ使用してください。** 通常のワークスペース作業では、AGY がツールの実行を自動承認します。WillDeep 側のサンドボックスは適用されず、コマンドがワークスペース外のファイルにアクセスする可能性があります。

<details>
<summary>自動割り当てを有効にして、選択された CLI を確認する</summary>

ワークスペースの外にインストールした CLI を Runtime ホストの `PATH` から実行できるようにします。設定画面で個別に指定するか、以下のグローバル設定を保存して、新しいセッションを開始してください。

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

`spawn_agent` の呼び出し履歴にある `executor` フィールドで、どの CLI が選ばれたかを確認できます。作業が完了したかどうかは、実行レポート、ファイルの変更、テスト結果で確認してください。詳しくは[外部エージェント](docs/EXTERNAL_AGENTS.md)と[サブエージェント](docs/SUBAGENTS.md)を参照してください。

</details>

### Runtime とクライアントを分離

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Agent ツール ──> 検証と監査
Phone relay┘             │
                         └── クライアント切断後も継続
```

ターミナルで開始したタスクを、スマートフォンで承認し、ブラウザで確認できます。実行、キャンセル、復旧、証拠収集は Runtime が管理します。

### コーディングタスクの評価結果

<details>
<summary>その他の社内評価の記録（24 問と 30 問）</summary>

| スナップショット | 正解率 | 範囲 |
|---|---:|---|
| WillDeep | 23 / 30、76.7% | 30 問の内部スナップショット |
| Claude Code | 24 / 30、80.0% | 30 問の内部スナップショット |
| Claude Code | 18 / 24、75.0% | 24 問の内部スナップショット |
| Codex | 比較資料に含む | 行名と時間は各レポートに記録 |

</details>

下図は `deepseek/deepseek-flash` を使った過去の **SWE-bench** の結果です。WillDeep `v0.195.0-rc2` は `verified-60-v1` で **60 問中 46 問（76.7%）** を解決し、全問でパッチを生成しました（生成率 100%）。所要時間は **2 時間 53 分** でした。Claude Code `2.1.351` は同じ問題セットで 60 問中 43 問（71.7%）を 2 時間 42 分で解決しました。

[![DeepSeek Flash を使った SWE-bench の比較。WillDeep と Claude Code は各 60 問、Codex と builtin は各 30 問を実行](docs/media/swe-bench-deepseek-flash.webp)](docs/media/swe-bench-deepseek-flash.webp)

図中の Codex と `builtin` は `verified-30-v1` でそれぞれ 30 問中 23 問を解決しました。総所要時間は同じ問題セット内で比較してください。ターン数やトークン数の集計方法はエージェントによって異なる場合があります。タスクの定義、再現手順、レポートは[モデル評価](docs/MODEL_EVAL.md)を参照してください。

### マウス操作と画像添付に対応する TUI

Ratatui TUI はマウススクロールとクリックに対応します。[MuseTerm](https://github.com/niuwoai/MuseTerm) と組み合わせると、ターミナルの会話の横で画像添付を確認できます。ブラウザが必要な場合は同じ Runtime の React Web クライアントを使えます。

### 制御されたブラウザ自動化

内蔵 Browser Use は macOS/Linux 向けの制限付き headless CDP 統合です。固定ページ操作、画像候補検索、制御された画像ダウンロードを提供します。ダウンロードは別承認で、公開 DNS、同一オリジンのリダイレクト、MIME、画像形式、サイズ、ピクセル数、artifact パスを検査します。

日常のブラウザプロファイルには接続せず、デスクトップ Computer Use も提供しません。Xedit の macOS Computer Use helper は別コンポーネントです。[ブラウザ自動化](docs/BROWSER_AUTOMATION.md)を参照してください。

## 30 秒で開始

```bash
npm install -g @niuwoai/willdeep@rc
willdeep --version
export SOMEIM_API_KEY=...
willdeep --workspace .
```

同じバイナリで Web と JSON 自動化も起動できます。

```bash
willdeep --web --workspace .
willdeep web
willdeep run --output json "リポジトリを調べて現在のリスクをまとめる"
```

## ドキュメント

- [CLI リファレンス](docs/CLI_REFERENCE.md)
- [TUI ガイド](docs/TUI_GUIDE.md)
- [Web ガイド](docs/WEB_GUIDE.md)
- [Runtime Daemon](docs/RUNTIME_DAEMON.md)
- [設定](docs/CONFIGURATION.md)
- [外部エージェント](docs/EXTERNAL_AGENTS.md)
- [ブラウザ自動化](docs/BROWSER_AUTOMATION.md)
- [モデル評価](docs/MODEL_EVAL.md)
- [アーキテクチャ](docs/ARCHITECTURE.md)

## 安全境界

Web モードは単一ユーザー向けで、アプリケーションレベルの多ユーザー認証はありません。外部 CLI は各サービスのアカウントとクォータを使い、派遣内容と選択ファイルを送信する場合があります。外部エージェントを有効にする前にポリシーを確認してください。

## ライセンス

Apache License 2.0。WillDeep の名称と商標はソースライセンスに含まれません。
