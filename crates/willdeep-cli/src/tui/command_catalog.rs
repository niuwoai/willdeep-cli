use unicode_width::UnicodeWidthStr;

use crate::i18n::Language;

/// `/help` 的正文：一行一条命令，用法与说明分列对齐。
///
/// 说明文案与补全菜单共用 [`command_candidates`]，两处永远不会各说各话；
/// 用法签名单列在这里，因为补全菜单只显示命令本身。
pub(super) fn help_text(language: Language) -> String {
    let usages = command_usages(language);
    let column = usages
        .iter()
        .map(|(usage, _)| UnicodeWidthStr::width(*usage))
        .max()
        .unwrap_or(0);
    let mut lines = vec![format!(
        "System: {}",
        language.text(
            "命令一览（提示词默认交给 Runtime 执行）",
            "Commands (prompts run on the Runtime by default)",
            "コマンド一覧（プロンプトは既定で Runtime が実行）",
        )
    )];
    for (usage, description) in usages {
        // 中文和日文占两列，补空格必须按显示宽度算，不能按字符数。
        let padding = " ".repeat(column.saturating_sub(UnicodeWidthStr::width(usage)));
        lines.push(format!("  {usage}{padding}  {description}"));
    }
    lines.push(format!(
        "  {}",
        language.text(
            "提示：以 ! 开头直接运行本地 Shell 命令（如 !git status）；在提示词里写 $技能名 直接调用技能；Ctrl+B 开关状态栏；Ctrl+E / Ctrl+G 外部编辑输入框。",
            "Tip: start your message with ! to run a shell command (e.g. !git status); write $skill-name to invoke a skill; Ctrl+B toggles the sidebar; Ctrl+E / Ctrl+G open an external editor.",
            "ヒント：先頭に ! を付けるとローカルシェルコマンドを実行できます（例: !git status）。$skill-name でスキル呼出、Ctrl+B でサイドバー切替、Ctrl+E / Ctrl+G で外部エディタ。",
        )
    ));
    lines.join("\n")
}

/// 每条命令的用法签名。占位符随语言走，中文用户不该对着 `<task>` 猜要填什么。
fn command_usages(language: Language) -> Vec<(&'static str, &'static str)> {
    let descriptions = command_candidates(language);
    let usages = match language {
        Language::ZhCn => [
            "/help",
            "/version",
            "/context",
            "/name [新名字]",
            "/fed [list|invite|join <链接>|say <名字> <内容>|group <群名> <成员...>|group say <群名> <内容>|stop <群名>|remove <名字>]",
            "/goal <文本>|off",
            "/plan",
            "/tools",
            "/thinking [show|hide]",
            "/effort",
            "/reasoning [show|<等级>|set <等级>|default|auto|reset]",
            "/compress",
            "/model [模型名]",
            "/credentials",
            "/map <符号、报错或文件:行号>",
            "/mcp [reload|oauth <名字>]",
            "/permissions [档位]",
            "/routing",
            "/mobile [show|hide|off]",
            "/webapp [status|start|stop|127.0.0.1:端口]",
            "/sidebar [on|off]",
            "/spacing [0-3]",
            "/uistyle [full|compact|status|no-status|breath-on|breath-off|tips-on|tips-off]",
            "/daemon [status|start|stop|restart|upgrade]",
            "/runtime <任务>",
            "/local <任务>",
            "/session <操作>",
            "/history [关键词]",
            "/groups",
            "/new",
            "/workspace [list|switch <id>]",
            "/agent instruct <id> <文本>",
            "/agents [list|catalog|sync]",
            "/diff",
            "/rewind",
            "/skills",
            "/clear",
            "/exit",
            "/schedule [list|history <id>|action <id> <revision> <action>]",
            "/attachments",
            "/queue",
            "/short",
            "/verbose",
        ],
        Language::En => [
            "/help",
            "/version",
            "/context",
            "/name [new name]",
            "/fed [list|invite|join <url>|say <name> <text>|group <name> <member...>|group say <name> <text>|stop <group>|remove <name>]",
            "/goal <text>|off",
            "/plan",
            "/tools",
            "/thinking [show|hide]",
            "/effort",
            "/reasoning [show|<level>|set <level>|default|auto|reset]",
            "/compress",
            "/model [model]",
            "/credentials",
            "/map <symbol, message or path:line>",
            "/mcp [reload|oauth <name>]",
            "/permissions [mode]",
            "/routing",
            "/mobile [show|hide|off]",
            "/webapp [status|start|stop|127.0.0.1:PORT]",
            "/sidebar [on|off]",
            "/spacing [0-3]",
            "/uistyle [full|compact|status|no-status|breath-on|breath-off|tips-on|tips-off]",
            "/daemon [status|start|stop|restart|upgrade]",
            "/runtime <task>",
            "/local <task>",
            "/session <action>",
            "/history [query]",
            "/groups",
            "/new",
            "/workspace [list|switch <id>]",
            "/agent instruct <id> <text>",
            "/agents [list|catalog|sync]",
            "/diff",
            "/rewind",
            "/skills",
            "/clear",
            "/exit",
            "/schedule [list|history <id>|action <id> <revision> <action>]",
            "/attachments",
            "/queue",
            "/short",
            "/verbose",
        ],
        Language::Ja => [
            "/help",
            "/version",
            "/context",
            "/name [新しい名前]",
            "/fed [list|invite|join <URL>|say <名前> <本文>|group <名前> <メンバー...>|group say <名前> <本文>|stop <名前>|remove <名前>]",
            "/goal <テキスト>|off",
            "/plan",
            "/tools",
            "/thinking [show|hide]",
            "/effort",
            "/reasoning [show|<レベル>|set <レベル>|default|auto|reset]",
            "/compress",
            "/model [モデル名]",
            "/credentials",
            "/map <シンボル、メッセージ、ファイル:行>",
            "/mcp [reload|oauth <名前>]",
            "/permissions [モード]",
            "/routing",
            "/mobile [show|hide|off]",
            "/webapp [status|start|stop|127.0.0.1:ポート]",
            "/sidebar [on|off]",
            "/spacing [0-3]",
            "/uistyle [full|compact|status|no-status|breath-on|breath-off|tips-on|tips-off]",
            "/daemon [status|start|stop|restart|upgrade]",
            "/runtime <タスク>",
            "/local <タスク>",
            "/session <操作>",
            "/history [検索語]",
            "/groups",
            "/new",
            "/workspace [list|switch <id>]",
            "/agent instruct <id> <テキスト>",
            "/agents [list|catalog|sync]",
            "/diff",
            "/rewind",
            "/skills",
            "/clear",
            "/exit",
            "/schedule [list|history <id>|action <id> <revision> <action>]",
            "/attachments",
            "/queue",
            "/short",
            "/verbose",
        ],
    };
    // 用法与说明按同一顺序声明，配错了就是把说明贴到别的命令上。
    let mut usages = usages.to_vec();
    usages.push(
        "/peers [list|send <session> <text>|reply <message> <text>|read <message>|open <session>]",
    );
    usages.push("/workflow [list|history|get <id>|stop <id>|retry <id>|resume <id>]");
    usages.push("/plugin");
    debug_assert!(
        usages
            .iter()
            .zip(descriptions.iter())
            .all(|(usage, (command, _))| usage
                .split(' ')
                .next()
                .is_some_and(|head| head == *command)),
        "help usages must stay aligned with command_candidates order"
    );
    usages
        .into_iter()
        .zip(descriptions)
        .map(|(usage, (_, description))| (usage, description))
        .collect()
}

/// 只按首个词识别命令，参数是否合法由对应处理器校验。
/// 绝对路径、未知命令和命令名的前缀都仍是普通提示词。
pub(super) fn is_command(prompt: &str) -> bool {
    let head = prompt.split_whitespace().next().unwrap_or_default();
    head.starts_with('/')
        && (head == "/permission-mode"
            || super::extension_commands::matches(prompt)
            || command_candidates(Language::En)
                .iter()
                .any(|(command, _)| *command == head))
}

/// 已识别的命令没有被处理器消费时，只在本地报告用法，不能落入模型提示词。
pub(super) fn invalid_command_arguments(language: Language, prompt: &str) -> String {
    let head = prompt.split_whitespace().next().unwrap_or_default();
    let usage = command_usages(language)
        .into_iter()
        .find(|(usage, _)| usage.split_whitespace().next() == Some(head))
        .map(|(usage, _)| usage)
        .unwrap_or(head);
    format!(
        "Error: {} {usage}",
        language.text(
            "命令参数无效。用法：",
            "Invalid command arguments. Usage:",
            "コマンドの引数が無効です。使用法:",
        )
    )
}

/// 这条指令在菜单里回车就能当场生效，不需要再补参数。
///
/// 范围收在两处的交集里：不带参数就有明确动作，而且 [`crate::tui::busy_input`]
/// 认定它运行中也能执行。后者是硬条件——菜单回车在事件循环里拿不到会话和
/// Runtime，只能走 `handle_slash_command` 这条本地路径。需要参数的
/// （`/goal` 要目标、`/model` 要选模型）和要开面板或碰 Runtime 的
/// （`/diff`、`/compress`、`/daemon`）不在这里，回车只是填进输入框。
pub(super) fn command_runs_immediately(command: &str) -> bool {
    matches!(
        command,
        "/help"
            | "/version"
            | "/plan"
            | "/tools"
            | "/thinking"
            | "/sidebar"
            | "/uistyle"
            | "/spacing"
            | "/clear"
            | "/short"
            | "/verbose"
            | "/name"
            | "/fed"
    )
}

pub(super) fn command_candidates(language: Language) -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "/help",
            language.text("查看帮助", "Show help", "ヘルプを表示"),
        ),
        (
            "/version",
            language.text(
                "查看 CLI 与 Runtime 的版本",
                "Show CLI and Runtime versions",
                "CLI と Runtime のバージョンを表示",
            ),
        ),
        (
            "/context",
            language.text(
                "估算系统提示词、工具集、各 MCP、历史与输出预留的 token 占用",
                "Estimate token usage for the system prompt, tool schemas, each MCP, history and output reserve",
                "システムプロンプト、ツール schema、各 MCP、履歴、出力予約の token を推定",
            ),
        ),
        (
            "/name",
            language.text(
                "查看或修改这台实例的名字（UUID 不变）",
                "Show or change this instance's name (the UUID stays)",
                "このインスタンスの名前を表示・変更（UUID は不変）",
            ),
        ),
        (
            "/fed",
            language.text(
                "联邦：与其他 willdeep 实例配对、列出联系人和发消息",
                "Federation: pair with other willdeep instances, list peers, send messages",
                "連携：他の willdeep インスタンスとペアリング・一覧・送信",
            ),
        ),
        (
            "/goal",
            language.text(
                "设置并立即执行持续目标",
                "Set and start a persistent goal",
                "継続目標を設定してすぐに実行",
            ),
        ),
        (
            "/plan",
            language.text(
                "展开或收起最新计划原始记录",
                "Toggle latest plan records",
                "最新計画の記録を展開・折りたたむ",
            ),
        ),
        (
            "/tools",
            language.text(
                "展开或收起阶段说明和工具调用",
                "Show or hide progress notes and tool calls",
                "進捗メモとツール呼び出しを展開・折りたたむ",
            ),
        ),
        (
            "/thinking",
            language.text(
                "显示或隐藏模型思考内容；Thought 摘要可点击展开",
                "Show or hide model reasoning; click Thought summaries to expand",
                "モデルの思考を表示・非表示。Thought の要約をクリックして展開",
            ),
        ),
        (
            "/effort",
            language.text(
                "打开分档选择器：轨道标出当前档位，左右键调整，Enter 应用",
                "Open the level picker: a track marks the current level; arrows adjust, Enter applies",
                "レベル選択画面。トラックが現在の段階を示し、左右キーで調整、Enter で適用",
            ),
        ),
        (
            "/reasoning",
            language.text(
                "打开分档选择器（也可用 /effort）；show 查看，set 选同名等级，default 恢复默认",
                "Open the level picker (alias /effort); show reads it, set picks command-named levels, default resets",
                "レベル選択画面（別名 /effort）。show で表示、set で同名レベル、default で既定に戻す",
            ),
        ),
        (
            "/compress",
            language.text(
                "压缩会话上下文",
                "Compress conversation context",
                "会話コンテキストを圧縮",
            ),
        ),
        (
            "/model",
            language.text(
                "列出、筛选或切换当前模型",
                "List, filter, or switch the current model",
                "現在のモデルを一覧・絞り込み・切替",
            ),
        ),
        (
            "/credentials",
            language.text(
                "管理服务密钥",
                "Manage service credentials",
                "サービスの認証情報を管理",
            ),
        ),
        (
            "/map",
            language.text(
                "在本地查找相关定义、调用和测试",
                "Find likely definitions, calls and tests locally",
                "定義・呼び出し・テストの候補をローカル検索",
            ),
        ),
        (
            "/mcp",
            language.text(
                "列出 MCP 服务与登录状态；Enter 授权，Ctrl+R 或 /mcp reload 立刻刷新，/mcp oauth <name>",
                "List MCP servers and sign-in state; Enter authorizes, Ctrl+R or /mcp reload refreshes immediately, /mcp oauth <name>",
                "MCP サーバーとログイン状態を一覧。Enter で認証、Ctrl+R または /mcp reload で即時更新、/mcp oauth <name>",
            ),
        ),
        (
            "/permissions",
            language.text(
                "切换审批模式：严格、智能审核、工作区可写、完全访问",
                // 别写 “workspace”：补全按说明也会匹配，会把 `/works` 抢走。
                "Switch approval mode: strict, smart review, write, or full access",
                "承認モードを切替：厳格・スマート審査・ワークスペース書き込み・フルアクセス",
            ),
        ),
        (
            "/routing",
            language.text(
                "配置 Root、Worker 与 Deep 模型路由",
                "Configure Root, Worker, and Deep model routing",
                "Root、Worker、Deep のモデルルーティングを設定",
            ),
        ),
        (
            "/mobile",
            language.text(
                "手机中继：由 Runtime 托管，在手机上跟进全部任务与审批",
                "Mobile relay hosted by the Runtime: follow all work and approvals from your phone",
                "モバイルリレー：Runtime が保持し、全タスクと承認をスマートフォンで確認",
            ),
        ),
        (
            "/webapp",
            language.text(
                "启动、停止或查看本地 Web App",
                "Start, stop, or inspect the local Web App",
                "ローカル Web App の起動・停止・確認",
            ),
        ),
        (
            "/sidebar",
            language.text(
                "显示或隐藏右侧状态栏",
                "Show or hide the status sidebar",
                "状態サイドバーの表示・非表示",
            ),
        ),
        (
            "/spacing",
            language.text(
                "设置聊天区行距（0 最紧凑，最大 3）",
                "Set the chat line spacing (0 is tightest, 3 is the maximum)",
                "チャットの行間を設定（0 が最も詰まり、最大 3）",
            ),
        ),
        (
            "/uistyle",
            language.text(
                "切换完整/简洁 UI，或显示/隐藏简洁 UI 底部状态栏",
                "Toggle full/compact UI or show/hide the compact bottom status bar",
                "完全/簡潔 UI、または簡潔 UI の下部ステータスバーを切替",
            ),
        ),
        (
            "/daemon",
            language.text(
                "查看、重启或升级执行命令的 Runtime",
                "Inspect, restart, or upgrade the Runtime that runs commands",
                "コマンドを実行する Runtime の確認・再起動・アップグレード",
            ),
        ),
        (
            "/runtime",
            language.text(
                "提交可分离的 Runtime 任务",
                "Submit a detachable Runtime task",
                "切り離し可能な Runtime タスクを送信",
            ),
        ),
        (
            "/local",
            language.text(
                "仅本轮使用进程内 Harness",
                "Use the in-process Harness for one turn",
                "このターンだけプロセス内 Harness を使用",
            ),
        ),
        (
            "/session",
            language.text(
                "管理、搜索或导出会话；children 委派、接管、脱离并设置通知与前置任务",
                "Manage, search, or export sessions; children delegates, takes over, detaches and sets notifications and prerequisites",
                "セッションの管理・検索・エクスポート。children で委任・引継ぎ・切り離し・通知と前提タスクの設定",
            ),
        ),
        (
            "/history",
            language.text(
                "打开最近会话面板并继续",
                "Open the recent Session panel and resume",
                "最近のセッションパネルを開いて再開",
            ),
        ),
        (
            "/groups",
            language.text(
                "打开群聊列表面板并进入",
                "Open the group list and enter one",
                "グループ一覧を開いて入る",
            ),
        ),
        (
            "/new",
            language.text(
                "开始一条不带历史的新会话",
                "Start a fresh Session with no history",
                "履歴を引き継がない新しいセッションを開始",
            ),
        ),
        (
            "/workspace",
            language.text(
                "打开工作区面板，选中即切换",
                "Open the Workspace panel and switch by selecting",
                "ワークスペースパネルを開き、選んで切替",
            ),
        ),
        (
            "/agent",
            language.text(
                "查看或控制子 Agent",
                "Inspect or control child Agents",
                "子 Agent の表示・操作",
            ),
        ),
        (
            "/agents",
            language.text(
                "管理专业智能体库和账号同步",
                "Manage specialist definitions and account synchronization",
                "専門エージェントとアカウント同期を管理",
            ),
        ),
        (
            "/diff",
            language.text(
                "打开 Diff Review Center",
                "Open Diff Review Center",
                "Diff Review Center を開く",
            ),
        ),
        (
            "/rewind",
            language.text(
                "回到第 N 步（对话与文件）",
                "Rewind to a step (conversation and files)",
                "ステップに戻す（会話とファイル）",
            ),
        ),
        (
            "/skills",
            language.text(
                "查看可用技能",
                "List available skills",
                "利用可能なスキルを表示",
            ),
        ),
        (
            "/clear",
            language.text(
                "清空聊天显示（历史仍在，换会话用 /new）",
                "Clear the chat display (history stays; /new starts a Session)",
                "チャット表示を消去（履歴は残る。新規は /new）",
            ),
        ),
        (
            "/exit",
            language.text("退出 TUI", "Exit the TUI", "TUI を終了"),
        ),
        (
            "/schedule",
            language.text(
                "通过 Runtime 管理定时任务与运行历史",
                "Manage scheduled tasks and run history through the Runtime",
                "Runtime の定期タスクと履歴を管理",
            ),
        ),
        (
            "/attachments",
            language.text(
                "管理草稿附件：列表、预览、编辑、删除与排序",
                "Manage draft attachments: list, preview, edit, remove and reorder",
                "下書きの添付を一覧・表示・編集・削除・並べ替え",
            ),
        ),
        (
            "/queue",
            language.text(
                "管理待发消息：编辑、删除或立即插话（Ctrl+Q）；/queue add 把 Ctrl+U 暂存的输入入队",
                "Manage queued messages: edit, delete or steer now (Ctrl+Q); /queue add queues what Ctrl+U set aside",
                "送信待ちを編集・削除・即時送達（Ctrl+Q）。/queue add は Ctrl+U で取っておいた入力を追加",
            ),
        ),
        (
            "/short",
            language.text(
                "切回简洁回复（默认）：进度只更新计划卡片，聊天留开工一句和最后结果",
                "Switch back to the short style (the default): progress updates the plan card; chat keeps one line and the result",
                "簡潔な応答に戻す（既定）：進捗は計画カードのみ、チャットは開始一行と最終結果",
            ),
        ),
        (
            "/verbose",
            language.text(
                "切换详细回复：每个阶段一句正文进度；默认是简洁回复，用 /short 切回",
                "Switch to detailed replies: one line of progress per phase; the default is short, /short switches back",
                "詳細な応答に切替：段階ごとに本文一行。既定は簡潔で、/short で戻せます",
            ),
        ),
        (
            "/peers",
            language.text(
                "独立会话协作：查看、发送、回复、已读与跳转",
                "Independent session coordination: list, send, reply, read and open",
                "独立セッションの一覧・送信・返信・既読・切替",
            ),
        ),
        (
            "/workflow",
            language.text(
                "查看工作流列表、阶段和节点；停止、重试或恢复运行",
                "List workflows, inspect phases and nodes; stop, retry or resume runs",
                "ワークフロー・段階・ノードを表示。停止・再試行・再開",
            ),
        ),
        (
            "/plugin",
            language.text(
                "列出已注册的插件命令及用法",
                "List registered plugin commands and usage",
                "登録済みプラグインコマンドと使用法を表示",
            ),
        ),
    ]
}

#[cfg(test)]
mod command_recognition_tests {
    use super::*;

    #[test]
    fn known_command_heads_remain_commands_even_with_invalid_arguments() {
        for (command, _) in command_candidates(Language::En) {
            assert!(is_command(command), "{command}");
            assert!(is_command(&format!("  {command}\tinvalid argument  ")));
        }
        for command in [
            "/permission-mode full-access",
            "/permission-mode invalid",
            "/plugin:demo:echo {}",
            "/plugin:invalid",
            "/plugin:",
        ] {
            assert!(is_command(command), "{command}");
        }
    }

    #[test]
    fn paths_and_unknown_slash_heads_are_prompts() {
        for prompt in [
            "",
            "/",
            "explain /help",
            "/wat",
            "/wat with text",
            "/Users/example/project 请检查",
            "/help/file inspect this",
            "/permissions-extra",
            "/permission-mode/file",
            "/plugins",
        ] {
            assert!(!is_command(prompt), "{prompt}");
        }
    }

    #[test]
    fn map_is_local_even_during_an_active_turn() {
        use super::super::{BusyInput, busy_input, narration};
        let query = "/map src/view.rs:9:3";
        assert_eq!(busy_input(query), BusyInput::RunNow);
        assert!(narration::is_display_only_command(query));
        assert!(!command_runs_immediately("/map"));
        assert!(!is_command("/map/file.rs"));
        for language in [Language::ZhCn, Language::En, Language::Ja] {
            assert!(help_text(language).contains("/map <"));
        }
    }

    #[test]
    fn invalid_arguments_show_localized_usage() {
        for language in [Language::ZhCn, Language::En, Language::Ja] {
            let error = invalid_command_arguments(language, "/verbose on");
            assert!(error.starts_with("Error:"));
            assert!(error.ends_with("/verbose"));
            assert!(!error.contains("unknown command"));
        }
        assert!(
            invalid_command_arguments(Language::En, "/compress invalid")
                .contains("Usage: /compress")
        );
    }
}
