# WillDeep

**長時間のコーディング作業を最後まで実行する Runtime。**

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [Español](README.es.md)

[![CI](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/niuwoai/willdeep-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/niuwoai/willdeep-rs)](https://github.com/niuwoai/willdeep-rs/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

WillDeep はローカル Runtime 上で長時間のコーディング作業を実行します。TUI、Web クライアント、スマートフォン中継はセッション、承認、タスク状態を共有します。ターミナルやブラウザを閉じても Runtime は処理を続けられます。

## 主な特徴

### Runtime とクライアントを分離

```text
TUI ───────┐
Web ───────┼──> Runtime Daemon ──> Agent ツール ──> 検証と監査
Phone relay┘             │
                         └── クライアント切断後も継続
```

ターミナルで開始したタスクを、スマートフォンで承認し、ブラウザで確認できます。実行、キャンセル、復旧、証拠収集は Runtime が管理します。

### コーディング評価で実用的な水準

内部のコーディングタスクのスナップショットでは、WillDeep は正解率と経過時間で Claude Code や Codex と同じ実用的な範囲にあります。異なるスナップショットなので、公開ランキングとして扱わずサンプルの範囲を明記しています。

| スナップショット | 正解率 | 範囲 |
|---|---:|---|
| WillDeep | 23 / 30、76.7% | 30 問の内部スナップショット |
| Claude Code | 24 / 30、80.0% | 30 問の内部スナップショット |
| Claude Code | 18 / 24、75.0% | 24 問の内部スナップショット |
| Codex | 比較資料に含む | 行名と時間は各レポートに記録 |

記録されたスナップショットでは完了時間も比較可能です。普遍的な順位を主張するものではありません。タスク定義とレポートは[モデル評価](docs/MODEL_EVAL.md)を参照してください。

### サブエージェント派遣を強化

WillDeep の派遣は、タスクパケット、ファイル許可リスト、ホスト検証を持つ Runtime 操作です。親エージェントは狭い責任範囲を選び、対象ファイルを宣言し、ホストの結果を受け取ります。

```toml
[external_agents]
claude = "auto"
codex = "auto"
agy = "auto"
```

`auto` では、適切な境界付き作業を `spawn_agent(executor=...)` に優先的に渡します。入力欄の `@agy`、`@codex`、`@claude`、`@external:<name>` は今回の実行器を選びます。Shell から CLI を直接起動する経路は拒否されるため、リクエストの意図、作業ディレクトリ、ファイル境界、検証、監査を迂回できません。

`ask` は毎回の明示指定を要求し、`off` は無効化します。否定、例、条件文、未知の名前は派遣を許可しません。

詳しくは[外部エージェント](docs/EXTERNAL_AGENTS.md)と[サブエージェント](docs/SUBAGENTS.md)を参照してください。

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
