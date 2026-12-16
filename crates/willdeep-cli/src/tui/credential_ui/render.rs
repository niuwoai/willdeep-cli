use super::*;

fn target(lines: &mut Vec<Line<'static>>, service: &str, origin: &str) {
    lines.push(Line::styled(
        service.to_owned(),
        MODAL_PANEL.add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(origin.to_owned()));
}

fn request_details(lines: &mut Vec<Line<'static>>, request: &Pending) {
    target(lines, &request.service, &request.origin);
    lines.push(Line::from(request.purpose.clone()));
}

fn manager(status: &Status, selected: usize, lang: Language) -> Vec<Line<'static>> {
    let unavailable = lang.text(
        "密钥存储当前不可用，收到请求时仅可单次使用",
        "Credential storage unavailable. Use once when requested.",
        "認証情報の保存先を利用できません。要求ごとに一度だけ使用できます",
    );
    let Some(current) = status.services.get(selected) else {
        if !status.persistent {
            return vec![unavailable.into()];
        }
        return vec![
            lang.text(
                "暂无可用服务",
                "No eligible services",
                "利用可能なサービスがありません",
            )
            .into(),
        ];
    };
    let mut lines = vec![Line::from(format!(
        "{} / {}    {}",
        selected + 1,
        status.services.len(),
        current.origin
    ))];
    let start = selected
        .saturating_sub(2)
        .min(status.services.len().saturating_sub(5));
    for (index, service) in status.services.iter().enumerate().skip(start).take(5) {
        let state = if !status.persistent {
            ""
        } else if service.inline {
            lang.text("    配置文件明文", "    Inline key", "    平文キー")
        } else if service.configured {
            lang.text("    已保存", "    Saved", "    保存済み")
        } else {
            lang.text("    未保存", "    Not saved", "    未保存")
        };
        let marker = if index == selected { "›" } else { " " };
        let style = if index == selected {
            MODAL_PANEL.add_modifier(Modifier::REVERSED)
        } else {
            MODAL_PANEL
        };
        lines.push(Line::styled(
            format!("{marker} {}{state}", service.service),
            style,
        ));
    }
    let actions = if !status.persistent {
        lines.push(unavailable.into());
        lang.text("↑↓ 切换服务", "↑↓ Select service", "↑↓ サービスを選択")
    } else if current.inline {
        lang.text(
            "↑↓ 切换 · Enter 迁移密钥",
            "↑↓ Select · Enter Migrate key",
            "↑↓ 選択 · Enter キー移行",
        )
    } else if current.configured {
        lang.text(
            "↑↓ 切换 · Enter 更新 · D 删除",
            "↑↓ Select · Enter Update · D Delete",
            "↑↓ 選択 · Enter 更新 · D 削除",
        )
    } else {
        lang.text(
            "↑↓ 切换 · Enter 添加密钥",
            "↑↓ Select · Enter Add credential",
            "↑↓ 選択 · Enter 認証情報を追加",
        )
    };
    lines.push(actions.into());
    lines
}

impl Dialog {
    fn lines(&self, lang: Language) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        match self {
            Self::Loading => lines.push(
                lang.text(
                    "正在读取服务…",
                    "Loading services…",
                    "サービスを読み込み中…",
                )
                .into(),
            ),
            Self::Sending => lines.push(lang.text("正在处理…", "Working…", "処理中…").into()),
            Self::Expired => lines.push(
                lang.text(
                    "输入已超时，内容已清除",
                    "Input timed out and was cleared",
                    "時間切れのため入力を消去しました",
                )
                .into(),
            ),
            Self::Failed => lines.push(
                lang.text(
                    "操作未完成，请检查服务后重试",
                    "Operation failed. Check the service and try again.",
                    "操作に失敗しました。サービスを確認して再試行してください",
                )
                .into(),
            ),
            Self::Manager { status, selected } => lines = manager(status, *selected, lang),
            Self::ConfirmMigrate(service) => {
                target(&mut lines, &service.service, &service.origin);
                lines.push(
                    lang.text(
                        "按 Y 将明文密钥迁入本地密钥库，并从当前配置移除",
                        "Press Y to move the inline key from this file to the local vault",
                        "Y で平文キーを設定からローカル保管庫へ移動",
                    )
                    .into(),
                );
            }
            Self::ConfirmDelete(service) => {
                target(&mut lines, &service.service, &service.origin);
                lines.push(
                    lang.text(
                        "按 Y 删除此服务已保存的密钥",
                        "Press Y to delete this saved credential",
                        "Y で保存済みの認証情報を削除",
                    )
                    .into(),
                );
            }
            Self::Invite(request, _) => {
                request_details(&mut lines, request);
                lines.push(
                    lang.text(
                        "确认服务和用途后按 Enter，进入私密输入",
                        "Check the service and purpose. Press Enter for private input.",
                        "サービスと用途を確認し、Enter で非公開入力を開始",
                    )
                    .into(),
                );
            }
            Self::Input(input) => {
                match &input.target {
                    Target::Request(request) => request_details(&mut lines, request),
                    Target::Save(service) => target(&mut lines, &service.service, &service.origin),
                }
                // Never interpolate the credential, even temporarily. A fixed
                // mask also keeps credential length out of terminal captures.
                let mask = if input.value.is_empty() {
                    lang.text(
                        "输入或粘贴密钥",
                        "Type or paste credential",
                        "認証情報を入力または貼り付け",
                    )
                } else {
                    "••••••••"
                };
                lines.push(Line::styled(
                    format!("  {mask}  "),
                    MODAL_PANEL.add_modifier(Modifier::REVERSED),
                ));
                if input.invalid {
                    lines.push(lang.text(
                        "输入已清除，请输入 1–4096 个可见 ASCII 字符，不含空格或换行",
                        "Cleared. Use 1–4096 printable ASCII characters without spaces or line breaks.",
                        "入力を消去しました。空白や改行なしの印字可能 ASCII 1–4096 文字で入力してください",
                    ).into());
                }
                let mode = match &input.target {
                    Target::Save(_) => lang.text(
                        "Enter 保存到本地密钥库",
                        "Enter Save in local vault",
                        "Enter ローカル保管庫に保存",
                    ),
                    Target::Request(_) if !input.can_remember() => {
                        lang.text("Enter 仅使用一次", "Enter Use once", "Enter 今回のみ使用")
                    }
                    Target::Request(_) if input.remember => lang.text(
                        "Enter 使用并保存到本地密钥库 · Tab 改为单次",
                        "Enter Use and save in local vault · Tab Use once",
                        "Enter 使用して保存 · Tab 今回のみ",
                    ),
                    Target::Request(_) => lang.text(
                        "Enter 仅使用一次 · Tab 改为记住",
                        "Enter Use once · Tab Remember",
                        "Enter 今回のみ使用 · Tab 保存",
                    ),
                };
                lines.push(mode.into());
            }
        }
        if !matches!(self, Self::Sending) {
            lines.push(lang.text("Esc 取消", "Esc Cancel", "Esc キャンセル").into());
        }
        lines
    }

    pub(in crate::tui) fn render(&self, frame: &mut ratatui::Frame<'_>, language: Language) {
        let area = frame.area();
        let width = modal_width(area);
        let panel = modal_block(
            language
                .text(" 服务密钥 ", " Service credentials ", " サービス認証情報 ")
                .to_owned(),
            MODAL_FG,
        );
        let body = Paragraph::new(self.lines(language))
            .style(MODAL_PANEL)
            .wrap(Wrap { trim: false });
        let rows = body.line_count(width.saturating_sub(4).max(1));
        let popup =
            rendering::centered_rect(width, (rows + 2).min(area.height as usize) as u16, area);
        paint_modal_halo(frame, popup);
        let content = panel.inner(popup);
        frame.render_widget(panel, popup);
        frame.render_widget(body, content);
        seal_modal_background(frame.buffer_mut(), popup);
    }
}
