//! TUI `!` 快捷 Shell 命令：输入以 `!` 开头时在当前工作区直接执行本地命令，
//! 不触发模型轮次，以轻量卡片展示在聊天区，并把脱敏后的最近结果留给下一条提示词参考。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use super::{TuiSender, UiMessage};
use crate::i18n::Language;

pub(super) const SHELL_CMD_PREFIX: &str = "ShellCmd: ";
pub(super) const MAX_PENDING_CONTEXT: usize = 5;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_UPDATE_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const MAX_CONTEXT_OUTPUT_BYTES: usize = 4 * 1024;
const MAX_DISPLAY_LINES: usize = 24;
const HEAD_DISPLAY_LINES: usize = 8;
const TAIL_DISPLAY_LINES: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellCommandStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellCommandEntry {
    pub(super) id: uuid::Uuid,
    pub(super) command: String,
    pub(super) status: ShellCommandStatus,
    #[serde(default)]
    pub(super) output: String,
    #[serde(default)]
    pub(super) exit_code: Option<i32>,
    #[serde(default)]
    pub(super) truncated: bool,
}

impl ShellCommandEntry {
    pub(super) fn running(id: uuid::Uuid, command: String) -> Self {
        Self {
            id,
            command,
            status: ShellCommandStatus::Running,
            output: String::new(),
            exit_code: None,
            truncated: false,
        }
    }
}

pub(super) fn is_bang_input(text: &str) -> bool {
    text.trim_start().starts_with('!')
}

pub(super) fn parse_command(text: &str) -> Option<&str> {
    text.trim_start().strip_prefix('!').map(str::trim)
}

pub(super) fn entry(record: &ShellCommandEntry) -> String {
    format!(
        "{SHELL_CMD_PREFIX}{}",
        serde_json::to_string(record).expect("ShellCommandEntry serializes")
    )
}

pub(super) fn decode(raw: &str) -> Option<ShellCommandEntry> {
    let payload = raw.strip_prefix(SHELL_CMD_PREFIX)?;
    serde_json::from_str(payload).ok()
}

pub(super) fn usage_notice(language: Language) -> String {
    language
        .text(
            "用法：!<命令>，在当前工作区直接运行 Shell 命令（例如 !git status）",
            "Usage: !<command> to run a shell command in the current workspace (e.g. !git status)",
            "使用法: !<コマンド> で現在のワークスペースでシェルコマンドを実行（例: !git status）",
        )
        .to_owned()
}

pub(super) fn render(record: &ShellCommandEntry, language: Language) -> Vec<Line<'static>> {
    let dot_color = match record.status {
        ShellCommandStatus::Running => Color::Yellow,
        ShellCommandStatus::Succeeded => Color::Green,
        ShellCommandStatus::Failed | ShellCommandStatus::TimedOut => Color::Red,
        ShellCommandStatus::Cancelled => Color::DarkGray,
    };
    let command_style = Style::default().fg(Color::LightBlue);
    let tree_style = Style::default().fg(Color::DarkGray);
    let output_style = Style::default().fg(Color::Gray);
    let muted_style = Style::default().fg(Color::DarkGray);
    let error_style = Style::default().fg(Color::Red);

    let mut header_spans = vec![
        Span::styled("● ", Style::default().fg(dot_color)),
        Span::styled(format!("! {}", record.command), command_style),
    ];
    match record.status {
        ShellCommandStatus::Running => {
            header_spans.push(Span::styled(
                format!("  {}", language.text("运行中…", "running…", "実行中…")),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::DIM),
            ));
        }
        ShellCommandStatus::Succeeded => {}
        ShellCommandStatus::Failed => {
            if let Some(code) = record.exit_code {
                header_spans.push(Span::styled(format!("  (exit {code})"), error_style));
            } else {
                header_spans.push(Span::styled(
                    format!("  ({})", language.text("失败", "failed", "失敗")),
                    error_style,
                ));
            }
        }
        ShellCommandStatus::Cancelled => {
            header_spans.push(Span::styled(
                format!("  ({})", language.text("已取消", "cancelled", "キャンセル")),
                muted_style,
            ));
        }
        ShellCommandStatus::TimedOut => {
            header_spans.push(Span::styled(
                format!(
                    "  ({})",
                    language.text("已超时", "timed out", "タイムアウト")
                ),
                error_style,
            ));
        }
    }

    let mut lines = vec![Line::from(header_spans)];
    let trimmed_output = record.output.trim_end_matches('\n');
    if trimmed_output.is_empty() {
        let placeholder = match record.status {
            ShellCommandStatus::Running => Some((
                language.text(
                    "执行中…（Esc 取消）",
                    "Running… (Esc to cancel)",
                    "実行中…（Esc でキャンセル）",
                ),
                muted_style,
            )),
            ShellCommandStatus::Succeeded => Some((
                language.text("(无输出)", "(no output)", "(出力なし)"),
                muted_style,
            )),
            ShellCommandStatus::Failed => None,
            ShellCommandStatus::Cancelled => Some((
                language.text(
                    "已取消执行",
                    "Command cancelled",
                    "コマンドをキャンセルしました",
                ),
                muted_style,
            )),
            ShellCommandStatus::TimedOut => Some((
                language.text(
                    "命令执行超时",
                    "Command timed out",
                    "コマンドがタイムアウトしました",
                ),
                error_style,
            )),
        };
        if let Some((text, style)) = placeholder {
            lines.push(Line::from(vec![
                Span::styled("  └ ", tree_style),
                Span::styled(text.to_owned(), style),
            ]));
        }
        return lines;
    }

    let all_lines: Vec<&str> = trimmed_output.lines().collect();
    let mut visible: Vec<(String, Style)> = Vec::new();
    if all_lines.len() <= MAX_DISPLAY_LINES {
        for line in all_lines {
            visible.push((line.to_owned(), output_style));
        }
    } else {
        let omitted = all_lines
            .len()
            .saturating_sub(HEAD_DISPLAY_LINES + TAIL_DISPLAY_LINES);
        for line in &all_lines[..HEAD_DISPLAY_LINES] {
            visible.push(((*line).to_owned(), output_style));
        }
        visible.push((
            language
                .text("… 省略 {n} 行 …", "… {n} lines omitted …", "… {n} 行省略 …")
                .replace("{n}", &omitted.to_string()),
            muted_style,
        ));
        for line in &all_lines[all_lines.len() - TAIL_DISPLAY_LINES..] {
            visible.push(((*line).to_owned(), output_style));
        }
    }
    if record.truncated {
        visible.push((
            language
                .text(
                    "… (输出已截断)",
                    "… (output truncated)",
                    "… (出力を切り詰めました)",
                )
                .to_owned(),
            muted_style,
        ));
    }

    for (idx, (content, style)) in visible.into_iter().enumerate() {
        let prefix = if idx == 0 { "  └ " } else { "    " };
        lines.push(Line::from(vec![
            Span::styled(prefix, tree_style),
            Span::styled(content, style),
        ]));
    }
    lines
}

/// 将最近完成的 `!` Shell 命令整理成模型可读的轻量上下文块，并在注入前脱敏和截断。
pub(super) fn format_context_blocks(entries: &[ShellCommandEntry]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.status != ShellCommandStatus::Running)
        .map(|entry| {
            let status = match entry.status {
                ShellCommandStatus::Succeeded => "succeeded".to_owned(),
                ShellCommandStatus::Failed => match entry.exit_code {
                    Some(code) => format!("failed (exit {code})"),
                    None => "failed".to_owned(),
                },
                ShellCommandStatus::Cancelled => "cancelled".to_owned(),
                ShellCommandStatus::TimedOut => "timed_out".to_owned(),
                ShellCommandStatus::Running => unreachable!(),
            };
            let redacted =
                willdeep_core::judge::redact_credentials_preserving_layout(&entry.output);
            let bounded = truncate_utf8(&redacted, MAX_CONTEXT_OUTPUT_BYTES);
            let body = bounded.trim_end();
            if body.is_empty() {
                format!(
                    "<local_shell command=\"{}\" status=\"{status}\">\n(no output)\n</local_shell>",
                    escape_attr(&entry.command)
                )
            } else {
                format!(
                    "<local_shell command=\"{}\" status=\"{status}\">\n{body}\n</local_shell>",
                    escape_attr(&entry.command)
                )
            }
        })
        .collect()
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// 剥离 ANSI 转义序列并处理 `\r` 进度覆盖，防止终端控制字符破坏 TUI 画面。
pub(super) fn sanitize_terminal_output(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut line_start = 0;
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI sequence: ESC [ ... final byte 0x40..=0x7e
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC sequence: ESC ] ... BEL or ST (ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        i += ch_len;
        match ch {
            '\r' => {
                if bytes.get(i) == Some(&b'\n') {
                    continue;
                }
                cleaned.truncate(line_start);
            }
            '\n' => {
                cleaned.push('\n');
                line_start = cleaned.len();
            }
            '\t' => cleaned.push_str("    "),
            c if c.is_control() => {}
            c => cleaned.push(c),
        }
    }
    cleaned
}

fn build_shell_command(command_text: &str, workspace: &Path) -> Command {
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", command_text]);
        cmd
    };
    #[cfg(not(windows))]
    let mut command = {
        let shell = resolve_user_shell();
        let mut cmd = Command::new(shell);
        cmd.arg("-c").arg(command_text);
        cmd
    };
    if workspace.is_dir() {
        command.current_dir(workspace);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.as_std_mut().process_group(0);
    command
}

#[cfg(unix)]
fn resolve_user_shell() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    if let Some(shell) = std::env::var_os("SHELL") {
        let path = PathBuf::from(shell);
        if path.is_absolute()
            && path.is_file()
            && path
                .metadata()
                .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
        {
            return path;
        }
    }
    PathBuf::from("/bin/sh")
}

#[cfg(unix)]
fn terminate_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
}

#[cfg(not(unix))]
fn terminate_tree(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
}

pub(super) fn spawn(
    id: uuid::Uuid,
    session_id: uuid::Uuid,
    command_text: String,
    workspace: PathBuf,
    tx: TuiSender,
) -> oneshot::Sender<()> {
    let (cancel_tx, cancel_rx) = oneshot::channel();
    tokio::spawn(async move {
        let entry = run_shell_command(
            id,
            session_id,
            command_text,
            &workspace,
            DEFAULT_TIMEOUT,
            cancel_rx,
            &tx,
        )
        .await;
        let _ = tx.send(UiMessage::ShellCommandFinished { session_id, entry });
    });
    cancel_tx
}

async fn run_shell_command(
    id: uuid::Uuid,
    session_id: uuid::Uuid,
    command_text: String,
    workspace: &Path,
    timeout: Duration,
    mut cancel_rx: oneshot::Receiver<()>,
    tx: &TuiSender,
) -> ShellCommandEntry {
    let mut command = build_shell_command(&command_text, workspace);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ShellCommandEntry {
                id,
                command: command_text,
                status: ShellCommandStatus::Failed,
                output: format!("failed to start shell command: {error}"),
                exit_code: None,
                truncated: false,
            };
        }
    };

    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(64);
    let mut reader_tasks = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let sender = chunk_tx.clone();
        reader_tasks.push(tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sender.send(buf[..n].to_vec()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    if let Some(mut stderr) = child.stderr.take() {
        let sender = chunk_tx.clone();
        reader_tasks.push(tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sender.send(buf[..n].to_vec()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    drop(chunk_tx);

    let mut raw_output = Vec::new();
    let mut truncated = false;
    let mut last_emit = Instant::now();
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    enum Termination {
        Exited(Option<i32>, bool),
        Cancelled,
        TimedOut,
        WaitError(std::io::Error),
    }

    let termination = loop {
        tokio::select! {
            biased;
            _ = &mut cancel_rx => {
                terminate_tree(&mut child);
                let _ = child.wait().await;
                break Termination::Cancelled;
            }
            _ = &mut deadline => {
                terminate_tree(&mut child);
                let _ = child.wait().await;
                break Termination::TimedOut;
            }
            maybe_chunk = chunk_rx.recv() => {
                if let Some(chunk) = maybe_chunk {
                    append_bounded(&mut raw_output, &chunk, &mut truncated);
                    if last_emit.elapsed() >= STREAM_UPDATE_INTERVAL {
                        last_emit = Instant::now();
                        let snapshot = ShellCommandEntry {
                            id,
                            command: command_text.clone(),
                            status: ShellCommandStatus::Running,
                            output: sanitize_terminal_output(&String::from_utf8_lossy(&raw_output)),
                            exit_code: None,
                            truncated,
                        };
                        let _ = tx.send(UiMessage::ShellCommandUpdated { session_id, entry: snapshot });
                    }
                } else {
                    match child.wait().await {
                        Ok(status) => break Termination::Exited(status.code(), status.success()),
                        Err(error) => break Termination::WaitError(error),
                    }
                }
            }
            status = child.wait() => {
                match status {
                    Ok(status) => break Termination::Exited(status.code(), status.success()),
                    Err(error) => break Termination::WaitError(error),
                }
            }
        }
    };

    if matches!(termination, Termination::Cancelled | Termination::TimedOut) {
        for task in reader_tasks {
            task.abort();
        }
    } else {
        // 进程刚退出时，把管道里还没收完的最后几块输出读干净（最多等 500ms，避免孙进程占着 fd 卡住）。
        let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let _ = tokio::time::timeout_at(drain_deadline, async {
            while let Some(chunk) = chunk_rx.recv().await {
                append_bounded(&mut raw_output, &chunk, &mut truncated);
            }
        })
        .await;
        for task in reader_tasks {
            task.abort();
        }
    }

    let mut output = sanitize_terminal_output(&String::from_utf8_lossy(&raw_output));
    let (status, exit_code) = match termination {
        Termination::Exited(code, true) => (ShellCommandStatus::Succeeded, code),
        Termination::Exited(code, false) => (ShellCommandStatus::Failed, code),
        Termination::Cancelled => (ShellCommandStatus::Cancelled, None),
        Termination::TimedOut => (ShellCommandStatus::TimedOut, None),
        Termination::WaitError(error) => {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&format!("failed to wait for shell command: {error}"));
            (ShellCommandStatus::Failed, None)
        }
    };

    ShellCommandEntry {
        id,
        command: command_text,
        status,
        output,
        exit_code,
        truncated,
    }
}

fn append_bounded(target: &mut Vec<u8>, chunk: &[u8], truncated: &mut bool) {
    let remaining = MAX_CAPTURE_BYTES.saturating_sub(target.len());
    let keep = remaining.min(chunk.len());
    if keep > 0 {
        target.extend_from_slice(&chunk[..keep]);
    }
    if keep < chunk.len() {
        *truncated = true;
    }
}

impl super::App {
    pub(super) fn start_shell_command(
        &mut self,
        id: uuid::Uuid,
        command: String,
        cancel: oneshot::Sender<()>,
    ) {
        let record = ShellCommandEntry::running(id, command);
        self.append_transcript(entry(&record));
        self.active_shell_commands.push((id, cancel));
        self.scroll_to_bottom();
    }

    pub(super) fn update_shell_command(&mut self, record: ShellCommandEntry, finished: bool) {
        if finished {
            self.active_shell_commands
                .retain(|(active_id, _)| *active_id != record.id);
            if record.status != ShellCommandStatus::Running {
                self.pending_shell_context.push(record.clone());
                if self.pending_shell_context.len() > MAX_PENDING_CONTEXT {
                    let overflow = self.pending_shell_context.len() - MAX_PENDING_CONTEXT;
                    self.pending_shell_context.drain(..overflow);
                }
            }
        }
        let encoded = entry(&record);
        if let Some(slot) = self
            .transcript
            .iter_mut()
            .rev()
            .find(|row| decode(row).is_some_and(|existing| existing.id == record.id))
        {
            *slot = encoded;
            self.transcript_render_cache = None;
        } else if finished {
            self.append_transcript(encoded);
        }
        if self.follow_bottom {
            self.scroll_to_bottom();
        }
    }

    pub(super) fn has_active_shell_commands(&self) -> bool {
        !self.active_shell_commands.is_empty()
    }

    pub(super) fn cancel_active_shell_commands(&mut self) -> usize {
        let active = std::mem::take(&mut self.active_shell_commands);
        let count = active.len();
        for (_, cancel) in active {
            let _ = cancel.send(());
        }
        count
    }

    pub(super) fn clear_pending_shell_context(&mut self) {
        self.pending_shell_context.clear();
    }
}

pub(super) fn try_submit(
    app: &mut super::App,
    session: &willdeep_core::Session,
    tx: &TuiSender,
) -> Option<bool> {
    let shell_cmd = parse_command(app.input.text())?.to_owned();
    let submitted = app.take_submitted_input();
    if shell_cmd.is_empty() {
        app.notice = Some(usage_notice(app.language));
        return Some(false);
    }
    app.note_prompt_submitted(&submitted);
    let id = uuid::Uuid::new_v4();
    let cancel = spawn(
        id,
        session.id,
        shell_cmd.clone(),
        session.workspace.clone(),
        tx.clone(),
    );
    app.start_shell_command(id, shell_cmd, cancel);
    Some(true)
}

pub(super) fn cancel_with_notice(app: &mut super::App) {
    if app.cancel_active_shell_commands() > 0 {
        app.notice = Some(
            app.language
                .text(
                    "正在取消本地 Shell 命令",
                    "Cancelling local shell command",
                    "ローカルシェルコマンドをキャンセルしています",
                )
                .to_owned(),
        );
    }
}

pub(super) fn apply_ui_message(
    app: &mut super::App,
    current_session: uuid::Uuid,
    session_id: uuid::Uuid,
    entry: ShellCommandEntry,
    finished: bool,
) {
    if session_id == current_session {
        app.update_shell_command(entry, finished);
        if finished {
            app.workspace_git_pending = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bang_commands_and_ignores_plain_prompts() {
        assert!(is_bang_input("!git push"));
        assert!(is_bang_input("  ! ls -la"));
        assert!(!is_bang_input("hello !world"));
        assert!(!is_bang_input("/help"));

        assert_eq!(parse_command("!git push"), Some("git push"));
        assert_eq!(parse_command("!  git status  "), Some("git status"));
        assert_eq!(parse_command("!"), Some(""));
        assert_eq!(parse_command("   !   "), Some(""));
        assert_eq!(parse_command("git push"), None);
    }

    #[test]
    fn sanitizes_ansi_escapes_and_carriage_returns() {
        assert_eq!(
            sanitize_terminal_output(
                "\x1b[32mTo gitssh.example:repo.git\x1b[0m\r\n34f49bff..06aad1b8  main -> main\n"
            ),
            "To gitssh.example:repo.git\n34f49bff..06aad1b8  main -> main\n"
        );
        assert_eq!(
            sanitize_terminal_output("counting 10%\rcounting 100%\ndone"),
            "counting 100%\ndone"
        );
        assert_eq!(
            sanitize_terminal_output("\x1b]8;;https://example.com\x07link\x1b]8;;\x07"),
            "link"
        );
    }

    #[test]
    fn renders_entry_matching_agy_tree_layout_and_folds_long_output() {
        let record = ShellCommandEntry {
            id: uuid::Uuid::new_v4(),
            command: "git push".to_owned(),
            status: ShellCommandStatus::Succeeded,
            output: "To gitssh.example:repo.git\n34f49bff..06aad1b8  main -> main\n".to_owned(),
            exit_code: Some(0),
            truncated: false,
        };
        let encoded = entry(&record);
        assert_eq!(decode(&encoded), Some(record.clone()));

        let lines: Vec<String> = render(&record, Language::En)
            .into_iter()
            .map(|line| line.to_string())
            .collect();
        assert_eq!(
            lines,
            vec![
                "● ! git push",
                "  └ To gitssh.example:repo.git",
                "    34f49bff..06aad1b8  main -> main",
            ]
        );

        let long_output = (1..=40)
            .map(|i| format!("line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let long_record = ShellCommandEntry {
            output: long_output,
            ..record
        };
        let rendered: Vec<String> = render(&long_record, Language::En)
            .into_iter()
            .map(|line| line.to_string())
            .collect();
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("17 lines omitted"))
        );
        assert!(rendered.last().unwrap().contains("line-40"));
    }

    #[test]
    fn context_blocks_redact_credentials_and_escape_attributes() {
        let record = ShellCommandEntry {
            id: uuid::Uuid::new_v4(),
            command: "echo \"hi\"".to_owned(),
            status: ShellCommandStatus::Succeeded,
            output: "Authorization: Bearer sk-secret-1234567890abcdef123456\nok\n".to_owned(),
            exit_code: Some(0),
            truncated: false,
        };
        let blocks = format_context_blocks(&[record]);
        assert_eq!(blocks.len(), 1);
        assert!(
            blocks[0]
                .starts_with("<local_shell command=\"echo &quot;hi&quot;\" status=\"succeeded\">")
        );
        assert!(!blocks[0].contains("sk-secret-1234567890abcdef123456"));
        assert!(blocks[0].contains("ok"));
        assert!(blocks[0].ends_with("</local_shell>"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn runs_command_in_workspace_captures_output_and_supports_cancellation() {
        let dir = std::env::temp_dir().join(format!("willdeep-bang-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let canonical = dir.canonicalize().unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let result = run_shell_command(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "pwd -P && echo err >&2".to_owned(),
            &canonical,
            Duration::from_secs(10),
            cancel_rx,
            &tx,
        )
        .await;
        assert_eq!(result.status, ShellCommandStatus::Succeeded);
        assert_eq!(result.exit_code, Some(0));
        assert!(
            result
                .output
                .contains(&canonical.to_string_lossy().to_string())
        );
        assert!(result.output.contains("err"));

        let (_cancel_tx2, cancel_rx2) = oneshot::channel();
        let failed = run_shell_command(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "echo boom; exit 7".to_owned(),
            &canonical,
            Duration::from_secs(10),
            cancel_rx2,
            &tx,
        )
        .await;
        assert_eq!(failed.status, ShellCommandStatus::Failed);
        assert_eq!(failed.exit_code, Some(7));
        assert!(failed.output.contains("boom"));

        let (cancel_tx3, cancel_rx3) = oneshot::channel();
        let dir_clone = canonical.clone();
        let tx_clone = tx.clone();
        let handle = tokio::spawn(async move {
            run_shell_command(
                uuid::Uuid::new_v4(),
                uuid::Uuid::new_v4(),
                "sleep 30".to_owned(),
                &dir_clone,
                Duration::from_secs(30),
                cancel_rx3,
                &tx_clone,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = cancel_tx3.send(());
        let cancelled = handle.await.unwrap();
        assert_eq!(cancelled.status, ShellCommandStatus::Cancelled);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tui_app_tracks_bang_shell_lifecycle_busy_routing_and_follow_up_context() {
        use super::super::{App, BusyInput, busy_input, rendering};

        assert_eq!(busy_input("!git status"), BusyInput::RunNow);
        assert_eq!(busy_input("  ! ls -la"), BusyInput::RunNow);

        let mut app = App::new(Vec::new(), Language::En);
        let id = uuid::Uuid::new_v4();
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        app.start_shell_command(id, "git push".to_owned(), cancel_tx);
        assert!(app.has_active_shell_commands());
        assert_eq!(app.transcript.len(), 1);

        let rendered_running =
            rendering::colored_transcript(&app.transcript, None, 80, Language::En);
        let running_text = rendered_running
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(running_text.contains("● ! git push"));

        let finished = ShellCommandEntry {
            id,
            command: "git push".to_owned(),
            status: ShellCommandStatus::Succeeded,
            output: "To gitssh.example:repo.git\n34f49bff..06aad1b8  main -> main\n".to_owned(),
            exit_code: Some(0),
            truncated: false,
        };
        app.update_shell_command(finished, true);
        assert!(!app.has_active_shell_commands());
        assert_eq!(app.transcript.len(), 1);

        let rendered_done = rendering::colored_transcript(&app.transcript, None, 80, Language::En);
        let done_text = rendered_done
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(done_text.contains("● ! git push"));
        assert!(done_text.contains("└ To gitssh.example:repo.git"));
        assert!(done_text.contains("34f49bff..06aad1b8  main -> main"));

        let enriched = app.enrich_prompt("continue", &willdeep_core::SkillCatalog::default());
        assert!(enriched.contains("<local_shell command=\"git push\" status=\"succeeded\">"));
        assert_eq!(
            willdeep_core::conversation::visible_user_text(&enriched),
            "continue"
        );
        app.clear_pending_shell_context();
        assert_eq!(
            app.enrich_prompt("continue", &willdeep_core::SkillCatalog::default()),
            "continue"
        );

        let id2 = uuid::Uuid::new_v4();
        let (cancel_tx2, mut cancel_rx2) = oneshot::channel();
        app.start_shell_command(id2, "sleep 10".to_owned(), cancel_tx2);
        assert_eq!(app.cancel_active_shell_commands(), 1);
        assert!(!app.has_active_shell_commands());
        assert!(cancel_rx2.try_recv().is_ok());
        assert!(cancel_rx.try_recv().is_err());
    }
}
