//! 单行间歇式使用技巧引导（!、$、@、/ 与常用快捷键）。
//!
//! 只占一行高度，并在「展示一小段 → 静默休息 → 下次换一条」的节拍中出现，
//! 既帮助发现高频技巧，又不常驻霸屏或干扰输入。

use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use super::App;
use crate::i18n::Language;

/// 启动后的静默缓冲，避免首屏刚打开就跳出提示，也保证所有同步布局测试不受扰动。
pub(super) const INITIAL_DELAY: Duration = Duration::from_secs(6);
/// 单条技巧可见时长。
pub(super) const VISIBLE_WINDOW: Duration = Duration::from_secs(12);
/// 两次提示之间的静默间隔。
pub(super) const QUIET_GAP: Duration = Duration::from_secs(38);
const MIN_TERMINAL_HEIGHT: u16 = 14;

struct TipEntry {
    zh: &'static str,
    en: &'static str,
    ja: &'static str,
}

impl TipEntry {
    fn text(&self, language: Language) -> &'static str {
        language.text(self.zh, self.en, self.ja)
    }
}

const TIPS: &[TipEntry] = &[
    TipEntry {
        zh: "以 ! 开头直接运行本地 Shell 命令，例如 !git status",
        en: "Start your message with ! to run a shell command, e.g. !git status",
        ja: "先頭に ! を付けるとローカルシェルコマンドを実行できます（例: !git status）",
    },
    TipEntry {
        zh: "输入 $技能名 可调用技能，输入 $ 浏览全部可用技能",
        en: "Type $skill-name to invoke a skill, or $ to browse available skills",
        ja: "$スキル名 でスキルを呼び出せます（$ だけで一覧を表示）",
    },
    TipEntry {
        zh: "输入 @ 可引用文件、内置角色或外部执行器（@agy / @codex / @claude）",
        en: "Type @ to reference files, built-in roles, or external executors (@agy / @codex / @claude)",
        ja: "@ でファイル・内蔵ロール・外部エグゼキュータ（@agy / @codex / @claude）を参照できます",
    },
    TipEntry {
        zh: "输入 / 打开命令菜单：/model 换模型、/diff 审阅改动、/help 看全部命令",
        en: "Type / for commands: /model switches models, /diff reviews changes, /help lists all",
        ja: "/ でコマンド一覧：/model でモデル切替、/diff で差分確認、/help で全一覧",
    },
    TipEntry {
        zh: "按 Ctrl+E / Ctrl+G 用外部编辑器起草提示词，Shift+Tab 切换审批档位",
        en: "Press Ctrl+E / Ctrl+G for an external editor; Shift+Tab switches approval mode",
        ja: "Ctrl+E / Ctrl+G で外部エディタを起動、Shift+Tab で承認モードを切替できます",
    },
    TipEntry {
        zh: "按 Ctrl+B 开关侧边栏，运行中按 ⌘/Ctrl+Enter 入队；/uistyle tips-off 可关闭提示",
        en: "Ctrl+B toggles the sidebar; ⌘/Ctrl+Enter queues while running; /uistyle tips-off hides tips",
        ja: "Ctrl+B でサイドバー切替、実行中は ⌘/Ctrl+Enter でキュー追加。/uistyle tips-off で非表示",
    },
];

pub(super) fn tip_for_elapsed(elapsed: Duration, language: Language) -> Option<&'static str> {
    let active = elapsed.checked_sub(INITIAL_DELAY)?;
    let cycle_secs = VISIBLE_WINDOW.as_secs() + QUIET_GAP.as_secs();
    let active_secs = active.as_secs();
    let in_cycle = active_secs % cycle_secs;
    if in_cycle >= VISIBLE_WINDOW.as_secs() {
        return None;
    }
    let index = (active_secs / cycle_secs) as usize % TIPS.len();
    Some(TIPS[index].text(language))
}

pub(super) fn current_line(app: &App, width: usize, canvas_height: u16) -> Option<Line<'static>> {
    line_at(app, width, canvas_height, Instant::now())
}

pub(super) fn line_at(
    app: &App,
    width: usize,
    canvas_height: u16,
    now: Instant,
) -> Option<Line<'static>> {
    if !app.ui.show_tips
        || canvas_height < MIN_TERMINAL_HEIGHT
        || width < 16
        || app.composer_expanded
        || !app.input.is_empty()
        || app.approval.is_some()
        || app.question.is_some()
        || app.has_open_overlay()
    {
        return None;
    }
    let elapsed = now.saturating_duration_since(app.tips_started_at);
    let tip = tip_for_elapsed(elapsed, app.language)?;
    let prefix = app.language.text("└ 提示：", "└ Tip: ", "└ ヒント：");
    let rendered = truncate_single_line(&format!("{prefix}{tip}"), width);
    Some(Line::from(Span::styled(
        rendered,
        Style::default().fg(Color::DarkGray),
    )))
}

fn truncate_single_line(text: &str, max_width: usize) -> String {
    let mut used = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > max_width {
            while !out.is_empty() && used + 1 > max_width {
                if let Some(last) = out.pop() {
                    used = used.saturating_sub(last.width().unwrap_or(0));
                }
            }
            if max_width >= 1 {
                out.push('…');
            }
            return out;
        }
        used += w;
        out.push(ch);
    }
    out
}

pub(super) fn help_content(
    language: Language,
    shortcut: crate::config::AttachmentShortcut,
) -> String {
    let content = match language {
        Language::ZhCn => {
            "全局\n  F1 / 空输入时 ?  打开帮助    Ctrl+C 退出\n  Ctrl+P 全局命令面板           Ctrl+R 或 /history 搜索历史会话并继续\n  Ctrl+X 停止当前轮次（含等待审批）\n  Esc 连按两次中断（无弹层时）    Ctrl+W 输入/聊天/活动/状态栏切换\n  Ctrl+B 或 /sidebar 显示/隐藏状态栏（默认隐藏）\n  Ctrl+S 文本选择/复制模式\n\n输入\n  空输入时 ↑ 历史输入选择（回填不发送）\n  Enter 发送                    Shift/Alt+Enter 或 Ctrl+J 换行\n  {attachment_key} 管理附件（保留草稿）\n  F2 展开/恢复大输入空间         Ctrl+A/E 行首/行尾\n  / 命令候选                    $ 技能候选\n  ↑/↓ 选择候选                  Enter/Tab 插入，Esc 关闭\n  Ctrl/Command+Shift+V 粘贴图片 Ctrl+D 删除附件\n  Ctrl+G 用外部编辑器编辑（$WILLDEEP_EDITOR / $VISUAL / $EDITOR）\n\n聊天与活动\n  直接拖动选择聊天文字           Ctrl/Cmd+C 或 Y 复制，Q 引用\n  双击代码块复制整块             MuseTerm 里点右上角 ⧉ 复制\n  Ctrl+F 搜索，Enter/Shift+Enter 前后跳转\n  PageUp/PageDown 翻页           Alt+↑/↓ 逐行滚动\n  Ctrl+Home/End 顶部/底部        Ctrl+O 展开工具活动\n  点击活动区聚焦，Enter/Space 展开或收起\n\n状态栏\n  Tab/Shift+Tab 选择分组         ↑/↓ 选择 Inbox 条目\n  Enter 详情，K 停止，R 重试     M 已读，Space 折叠，Esc 返回\n  点击标题折叠，点击条目看详情，滚轮滚动内容"
        }
        Language::En => {
            "Global\n  F1 / ? on empty prompt  Open help    Ctrl+C Exit\n  Ctrl+P Command palette     Ctrl+R or /history Search and continue a Session\n  Ctrl+X Stop current turn (including approval waits)\n  Esc twice Interrupt (without a modal)   Ctrl+W Switch Prompt/Chat/Activity/Status\n  Ctrl+B or /sidebar Show/hide Status (hidden by default)\n  Ctrl+S Text selection mode\n\nPrompt\n  ↑ on empty prompt: history (insert without sending)\n  Enter Send                 Shift/Alt+Enter or Ctrl+J Newline\n  {attachment_key} Manage attachments (keep draft)\n  F2 Expand/restore composer Ctrl+A/E Line start/end\n  / Command suggestions      $ Skill suggestions\n  ↑/↓ Select                 Enter/Tab Insert, Esc Close\n  Ctrl/Command+Shift+V Paste image      Ctrl+D Remove attachment\n  Ctrl+G Edit in external editor ($WILLDEEP_EDITOR / $VISUAL / $EDITOR)\n\nChat and activity\n  Drag to select chat text   Ctrl/Cmd+C or Y copy, Q quote\n  Double-click a code block to copy it whole\n  MuseTerm: click ⧉ Copy at the block's top-right\n  Ctrl+F Search, Enter/Shift+Enter Previous/next match\n  PageUp/PageDown Page        Alt+↑/↓ Scroll one line\n  Ctrl+Home/End Top/Bottom    Ctrl+O Expand tool activity\n  Click activity to focus, Enter/Space to expand or collapse\n\nStatus sidebar\n  Tab/Shift+Tab Select section     ↑/↓ Select Inbox item\n  Enter Details, K Stop, R Retry   M Read, Space Toggle, Esc Return\n  Click headers to toggle, items for details, wheel to scroll"
        }
        Language::Ja => {
            "グローバル\n  F1 / 空入力で ?  ヘルプ       Ctrl+C 終了\n  Ctrl+P コマンドパレット        Ctrl+R または /history 履歴セッションを検索して再開\n  Ctrl+X 現在のターンを停止（承認待ちも対象）\n  Esc 2回 中断（モーダルなし）    Ctrl+W 入力/チャット/アクティビティ/状態を切替\n  Ctrl+B または /sidebar で状態欄を表示/非表示（既定は非表示）\n  Ctrl+S テキスト選択モード\n\n入力\n  空入力で ↑ 入力履歴（挿入のみ）\n  Enter 送信                     Shift/Alt+Enter または Ctrl+J 改行\n  {attachment_key} 添付を管理（下書き保持）\n  F2 入力欄を拡大/復元            Ctrl+A/E 行頭/行末\n  / コマンド候補                 $ スキル候補\n  ↑/↓ 選択                       Enter/Tab 挿入、Esc 閉じる\n  Ctrl/Command+Shift+V 画像貼付   Ctrl+D 添付削除\n  Ctrl+G 外部エディタで編集（$WILLDEEP_EDITOR / $VISUAL / $EDITOR）\n\nチャットとアクティビティ\n  ドラッグで文字選択              Ctrl/Cmd+C / Y コピー、Q 引用\n  コードブロックをダブルクリックで全体コピー\n  MuseTerm では右上の ⧉ コピーをクリック\n  Ctrl+F 検索、Enter/Shift+Enter 前後の一致へ\n  PageUp/PageDown ページ移動      Alt+↑/↓ 1 行スクロール\n  Ctrl+Home/End 先頭/末尾         Ctrl+O ツール詳細\n  アクティビティをクリックして、Enter/Space で開閉\n\n状態サイドバー\n  Tab/Shift+Tab セクション選択    ↑/↓ Inbox 項目選択\n  Enter 詳細、K 停止、R 再実行    M 既読、Space 開閉、Esc 入力へ\n  見出しで開閉、項目で詳細、ホイールでスクロール"
        }
    };
    content
        .replace("{attachment_key}", shortcut.label())
        .replace(
            "Ctrl/Command+Shift+V",
            "Alt+V / Ctrl+V / Ctrl/Command+Shift+V",
        )
        .replace("$ 技能候选", "$ 技能候选\n  @ MCP → 智能体 → 文件候选")
        .replace(
            "$ Skill suggestions",
            "$ Skill suggestions\n  @ MCP → Agents → Files",
        )
        .replace(
            "$ スキル候補",
            "$ スキル候補\n  @ MCP → エージェント → ファイル",
        )
        .replace(
            "Ctrl+S 文本选择/复制模式",
            "Ctrl+S 文本选择/复制模式        Ctrl+L 链接与图片面板",
        )
        .replace(
            "Ctrl+S Text selection mode",
            "Ctrl+S Text selection mode      Ctrl+L Links and images",
        )
        .replace(
            "Ctrl+S テキスト選択モード",
            "Ctrl+S テキスト選択モード       Ctrl+L リンクと画像",
        )
        .replace(
            "Enter 发送                    Shift/Alt+Enter 或 Ctrl+J 换行",
            "Enter 发送（Cmd/Ctrl+Enter 入队） Shift/Alt+Enter 或 Ctrl+J 换行",
        )
        .replace(
            "Enter Send                 Shift/Alt+Enter or Ctrl+J Newline",
            "Enter Send (Cmd/Ctrl+Enter Queue) Shift/Alt+Enter or Ctrl+J Newline",
        )
        .replace(
            "Enter 送信                     Shift/Alt+Enter または Ctrl+J 改行",
            "Enter 送信（Cmd/Ctrl+Enter 追加） Shift/Alt+Enter または Ctrl+J 改行",
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_is_silent_initially_then_rotates_with_quiet_gaps() {
        assert_eq!(tip_for_elapsed(Duration::from_secs(0), Language::En), None);
        assert_eq!(tip_for_elapsed(Duration::from_secs(5), Language::En), None);

        let first = tip_for_elapsed(Duration::from_secs(6), Language::En).unwrap();
        assert!(first.contains('!'));
        assert_eq!(
            tip_for_elapsed(Duration::from_secs(17), Language::En),
            Some(first)
        );

        // Quiet gap between tips.
        assert_eq!(tip_for_elapsed(Duration::from_secs(18), Language::En), None);
        assert_eq!(tip_for_elapsed(Duration::from_secs(55), Language::En), None);

        // Next window rotates to `$` skills, then `@` references.
        let second = tip_for_elapsed(Duration::from_secs(56), Language::En).unwrap();
        assert!(second.contains('$'));
        let third = tip_for_elapsed(Duration::from_secs(106), Language::En).unwrap();
        assert!(third.contains('@'));
    }

    #[test]
    fn line_respects_show_tips_setting_typing_and_small_screens() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        let active_now = app.tips_started_at + INITIAL_DELAY + Duration::from_secs(1);
        let rendered = line_at(&app, 80, 24, active_now).expect("tip visible during window");
        assert!(rendered.to_string().starts_with("└ 提示："));
        assert!(rendered.to_string().contains('!'));

        // Narrow terminal truncates cleanly to a single line.
        let narrow = line_at(&app, 20, 24, active_now).expect("tip fits narrow line");
        assert!(narrow.to_string().ends_with('…'));

        // Hidden when screen too short, user is typing, or setting is off.
        assert!(line_at(&app, 80, 12, active_now).is_none());
        app.input.insert("hello");
        assert!(line_at(&app, 80, 24, active_now).is_none());
        app.input.take();
        app.ui.show_tips = false;
        assert!(line_at(&app, 80, 24, active_now).is_none());
    }

    #[test]
    fn uistyle_toggles_tips_and_both_tui_layouts_render_single_line_tip() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let skills = willdeep_core::SkillCatalog::default();
        let session = willdeep_core::Session::new(std::path::PathBuf::from("/tmp"), None, "test");

        for mode in [crate::config::UiMode::Full, crate::config::UiMode::Compact] {
            let mut app = App::new(Vec::new(), Language::En);
            app.ui.mode = mode;
            app.tips_started_at = Instant::now() - INITIAL_DELAY - Duration::from_secs(1);

            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            crate::tui::draw(&mut terminal, &mut app, &skills, &session).unwrap();
            let screen = (0..24)
                .map(|y| {
                    (0..100)
                        .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                screen.contains("└ Tip: Start your message with !"),
                "{mode:?}:\n{screen}"
            );

            assert!(app.handle_slash_command("/uistyle tips-off", &skills));
            assert!(!app.ui.show_tips);
            crate::tui::draw(&mut terminal, &mut app, &skills, &session).unwrap();
            let hidden = (0..24)
                .map(|y| {
                    (0..100)
                        .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!hidden.contains("└ Tip:"), "{mode:?}:\n{hidden}");

            assert!(app.handle_slash_command("/uistyle tips-on", &skills));
            assert!(app.ui.show_tips);
        }
    }
}
