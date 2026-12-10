use super::*;

impl App {
    fn take_status_notice(&mut self) -> Option<String> {
        if let Some((held_notice, deadline)) = &self.notice_hold
            && self.notice.as_deref() == Some(held_notice.as_str())
            && Instant::now() < *deadline
        {
            return self.notice.clone();
        }
        self.notice_hold = None;
        self.notice.take()
    }

    pub(super) fn status_line(&mut self) -> String {
        let status = self
            .take_status_notice()
            .unwrap_or_else(|| self.plain_status_line());
        // 审批/提问是当前必须处理的阻塞点，选择模式和普通通知也不能盖住它。
        let status = if let Some(wait) = self.human_turn_wait()
            && !status.contains(wait)
        {
            format!(
                "{} | {status}",
                self.turn_phase_summary().unwrap_or_else(|| wait.to_owned())
            )
        } else {
            status
        };
        // A pending-queue notice must not conceal the explicit result of the
        // turn that just ended. Keep both until a new turn begins.
        let status = if !self.running
            && self.human_turn_wait().is_none()
            && let Some(outcome) = self.last_turn_outcome
            && !status.contains(outcome.label(self.language))
        {
            format!("{} | {status}", self.idle_turn_status())
        } else {
            status
        };
        if self.peer_unread > 0 {
            format!(
                "{} {} · /peers | {status}",
                self.language.text("协作未读", "Peer unread", "連携未読"),
                self.peer_unread
            )
        } else {
            status
        }
    }

    /// The status without consuming a held notice. Animation frames use this
    /// so a 100ms repaint never makes a timed notice disappear early.
    fn plain_status_line(&self) -> String {
        if self.native_selection_mode {
            return self
                .language
                .text(
                    "终端原生选择 · 拖选后可用右键复制 · Esc 恢复 WillDeep 鼠标操作",
                    "Native terminal selection · drag, then right-click to copy · Esc restores WillDeep mouse controls",
                    "端末の標準選択 · ドラッグ後に右クリックでコピー · Esc でマウス操作を復元",
                )
                .to_owned();
        }
        if self.selection_mode {
            return self
                .language
                .text(
                    "文本选择模式 · 鼠标拖选 · Ctrl/Cmd+C 或 Y 复制 · Q 引用 · Esc 退出",
                    "Text selection · drag · Ctrl/Cmd+C or Y copy · Q quote · Esc exits",
                    "テキスト選択 · ドラッグ · Ctrl/Cmd+C / Y コピー · Q 引用 · Esc 終了",
                )
                .to_owned();
        }
        let input_tokens = self.latest_usage.input_tokens.unwrap_or(0);
        let output_tokens = self.latest_usage.output_tokens.unwrap_or(0);
        let input = format_token_count(input_tokens);
        let output = format_token_count(output_tokens);
        let cache = cache_hit_rate(&self.latest_usage)
            .map(|rate| {
                format!(
                    " · {} {rate:.2}%",
                    self.language.text("缓存", "cache", "キャッシュ")
                )
            })
            .unwrap_or_default();
        let context_tokens = self.context_tokens.max(input_tokens);
        let context_pct = context_tokens.saturating_mul(100) / self.context_window.max(1);
        let elapsed = format_elapsed_span(
            self.turn_started
                .map(|value| value.elapsed())
                .or(self.last_elapsed)
                .unwrap_or_default()
                .as_secs_f32(),
            1,
        );
        if self.running {
            format!(
                "{} · {}: {} · {} {context_pct}% · {} ↑{input} ↓{output}{cache}{queued} · {} · F1",
                self.turn_phase_summary().unwrap_or_else(|| self
                    .language
                    .text("运行中", "Running", "実行中")
                    .to_owned()),
                self.language.text("焦点", "Focus", "フォーカス"),
                focus_label(self.focus, self.language),
                self.language.text("上下文", "context", "コンテキスト"),
                self.language.text("最近", "latest", "直近"),
                // 运行中最该被看见的是「怎么停下来」，不是文本选择的快捷键。
                self.language
                    .text("Esc×2 中断", "Esc×2 interrupt", "Esc×2 中断"),
                queued = if self.queued_prompts.is_empty() {
                    String::new()
                } else {
                    format!(
                        " · {} {}",
                        self.language.text("待发", "queued", "送信待ち"),
                        self.queued_prompts.len()
                    )
                }
            )
        } else {
            format!(
                "{} · {}: {} · {} {context_pct}% · {} ↑{input} ↓{output}{cache} · {elapsed} · {} · Ctrl+S {} · F1",
                self.essential_turn_status()
                    .unwrap_or_else(|| self.idle_turn_status()),
                self.language.text("焦点", "Focus", "フォーカス"),
                focus_label(self.focus, self.language),
                self.language.text("上下文", "context", "コンテキスト"),
                self.language.text("最近", "latest", "直近"),
                self.language.text(
                    "Ctrl+G外部编辑",
                    "Ctrl+G external editor",
                    "Ctrl+G 外部エディタ",
                ),
                self.language.text("选择", "select", "選択")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_status_advertises_external_editor_without_send_or_queue_hints() {
        for (language, expected, replaced) in [
            (Language::ZhCn, "Ctrl+G外部编辑", "Enter 发送"),
            (Language::En, "Ctrl+G external editor", "Enter sends"),
            (Language::Ja, "Ctrl+G 外部エディタ", "Enter で送信"),
        ] {
            let mut app = App::new(Vec::new(), language);
            let status = app.status_line();
            assert!(status.contains(expected), "{status}");
            assert!(status.contains("Ctrl+S"), "{status}");
            assert!(status.ends_with("F1"), "{status}");
            assert!(!status.contains(replaced), "{status}");
            assert!(!status.contains("Cmd/Ctrl+Enter"), "{status}");
        }
    }

    #[test]
    fn running_status_shows_a_single_esc_prefix() {
        for (language, expected) in [
            (Language::ZhCn, "Esc×2 中断"),
            (Language::En, "Esc×2 interrupt"),
            (Language::Ja, "Esc×2 中断"),
        ] {
            let mut app = App::new(Vec::new(), language);
            app.running = true;
            let status = app.status_line();
            assert!(status.contains(expected), "{status}");
            assert!(!status.contains("Esc Esc"), "{status}");
        }
    }
}
