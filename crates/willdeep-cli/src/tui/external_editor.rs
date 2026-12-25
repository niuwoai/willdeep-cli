//! Ctrl+E / Ctrl+G：把输入框交给外部编辑器，行为照 `crontab -e` / `git commit`。
//!
//! 把当前输入写进临时文件，暂时交出终端，阻塞等编辑器退出，再读回来填进
//! 输入框——只填不发，用户看一眼再按 Enter。GUI 编辑器必须用会阻塞的写法
//! （`mate -w`、`code --wait`、`qe -w`），否则一打开就返回，读回的还是原文。

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    EventStream,
};
use crossterm::{execute, terminal};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// 查找顺序：本工具专用变量优先，然后与 crontab / git 一致。
const EDITOR_ENV_VARS: [&str; 3] = ["WILLDEEP_EDITOR", "VISUAL", "EDITOR"];
#[cfg(windows)]
const FALLBACK_EDITOR: &str = "notepad";
#[cfg(not(windows))]
const FALLBACK_EDITOR: &str = "vi";
/// shell 找不到命令时的退出码。
const COMMAND_NOT_FOUND_EXIT: i32 = 127;
const TEMP_FILE_PREFIX: &str = "willdeep-prompt-";
/// `.md` 让编辑器按 Markdown 高亮。
const TEMP_FILE_SUFFIX: &str = ".md";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum EditorOutcome {
    /// 读回了新内容，替换输入框。
    Replaced(String),
    /// 内容没变。
    Unchanged,
    /// 清空了原本非空的输入：按 git 的习惯当作放弃，保留原文。
    Emptied,
    /// 编辑器非 0 退出（vim 的 `:cq`）或在等待时按了 Ctrl+C：放弃。
    Cancelled(Option<i32>),
    /// 编辑器命令不存在。
    NotFound,
}

/// 从环境里挑编辑器命令；空值跳过，全没有就用系统兜底。
pub(super) fn resolve_editor(lookup: impl Fn(&str) -> Option<String>) -> String {
    EDITOR_ENV_VARS
        .iter()
        .filter_map(|name| lookup(name))
        .map(|value| value.trim().to_owned())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| FALLBACK_EDITOR.to_owned())
}

/// 编辑器写回的内容怎么落到输入框。编辑器几乎都会在末尾补一个换行，去掉
/// 末尾空行；开头与中间的空白原样保留。
pub(super) fn interpret_edit(original: &str, edited: &str) -> EditorOutcome {
    let edited = edited.trim_end_matches(['\n', '\r']);
    if edited == original.trim_end_matches(['\n', '\r']) {
        EditorOutcome::Unchanged
    } else if edited.trim().is_empty() && !original.trim().is_empty() {
        EditorOutcome::Emptied
    } else {
        EditorOutcome::Replaced(edited.to_owned())
    }
}

/// 将编辑器配置拆分成可执行文件与参数，不经过 `sh -c` 或任何 shell 解释。
///
/// 支持带空格的引号路径和常规参数（如 `code --wait`、
/// `"/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl" -w`），
/// 同时拒绝控制字符、未闭合引号以及未加引号的 shell 拼接/重定向元字符。
pub(super) fn parse_editor_command(editor: &str) -> Result<(String, Vec<String>)> {
    if editor.chars().any(char::is_control) {
        bail!("editor command cannot contain control characters");
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut token_started = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut chars = editor.chars().peekable();

    while let Some(ch) = chars.next() {
        if escaped {
            current.push(ch);
            token_started = true;
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    #[cfg(windows)]
                    let escape_next = matches!(chars.peek(), Some('"'));
                    #[cfg(not(windows))]
                    let escape_next = matches!(chars.peek(), Some('"' | '\\'));
                    if escape_next {
                        escaped = true;
                    } else {
                        current.push(ch);
                    }
                }
                _ => current.push(ch),
            }
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                token_started = true;
            }
            '"' => {
                in_double = true;
                token_started = true;
            }
            #[cfg(not(windows))]
            '\\' => {
                escaped = true;
                token_started = true;
            }
            c if c.is_whitespace() => {
                if token_started {
                    tokens.push(std::mem::take(&mut current));
                    token_started = false;
                }
            }
            ';' | '|' | '&' | '<' | '>' | '`' => {
                bail!("editor command contains disallowed shell metacharacter `{ch}`");
            }
            '$' if chars.peek() == Some(&'(') => {
                bail!("editor command contains disallowed shell substitution `$()`");
            }
            _ => {
                current.push(ch);
                token_started = true;
            }
        }
    }

    if in_single || in_double || escaped {
        bail!("editor command has an unterminated quote or escape");
    }
    if token_started {
        tokens.push(current);
    }
    let mut iter = tokens.into_iter();
    let Some(program) = iter.next().filter(|value| !value.is_empty()) else {
        bail!("editor command is empty");
    };
    Ok((program, iter.collect()))
}

/// 构造参数化编辑器进程：直接启动可执行文件并将临时文件路径作为独立参数传入，
/// 路径里的空格无需转义，也绝不经由 shell 解析环境变量。
fn editor_process(editor: &str, file: &Path) -> Result<tokio::process::Command> {
    let (program, args) = parse_editor_command(editor)?;
    let mut command = tokio::process::Command::new(program);
    command.args(args).arg(file);
    Ok(command)
}

fn temp_file_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "{TEMP_FILE_PREFIX}{}{TEMP_FILE_SUFFIX}",
        uuid::Uuid::new_v4()
    ))
}

/// 退出 TUI 的终端接管，把屏幕还给编辑器。
fn suspend(term: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    terminal::disable_raw_mode()?;
    execute!(
        term.backend_mut(),
        DisableMouseCapture,
        DisableBracketedPaste,
        terminal::LeaveAlternateScreen
    )?;
    term.show_cursor()?;
    Ok(())
}

fn resume(term: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    terminal::enable_raw_mode()?;
    execute!(
        term.backend_mut(),
        terminal::EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture
    )?;
    // 备用屏是新的，ratatui 的上一帧缓冲不再可信，整屏重画。
    term.clear()?;
    Ok(())
}

pub(super) struct EditorSession {
    pub(super) outcome: EditorOutcome,
    /// 临时文件没删掉：路径和原因，交给界面提示，不静默留一份草稿在磁盘上。
    pub(super) leftover: Option<String>,
}

/// 用外部编辑器编辑 `original`。
///
/// `events` 会被换成一个新的 `EventStream`：旧的那个在后台线程里读着 stdin，
/// 不先停掉它，vim 收到的按键会被它抢走一部分。
pub(super) async fn edit(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    events: &mut EventStream,
    editor: &str,
    original: &str,
    workspace: Option<&Path>,
) -> Result<EditorSession> {
    // 挂起终端前先校验编辑器命令语法，避免非法配置导致屏幕闪烁或遗留草稿文件。
    parse_editor_command(editor)?;
    let file = temp_file_path();
    std::fs::write(&file, original)
        .with_context(|| format!("write prompt draft to {}", file.display()))?;
    drop(std::mem::replace(events, EventStream::new()));
    // 编辑器继承的 stdin 是过滤后的 pty，先把真实终端的大小同步过去，
    // 否则全屏编辑器会按过期的尺寸排版。
    crate::gallery::sync_window_size();
    suspend(term)?;
    let status = run_editor(editor, &file, workspace).await;
    // 不管编辑器怎么结束，终端都要先收回来，否则错误提示没地方显示。
    let resumed = resume(term);
    let edited = std::fs::read_to_string(&file);
    let leftover = std::fs::remove_file(&file)
        .err()
        .map(|error| format!("{}: {error}", file.display()));
    resumed?;
    let outcome = match status? {
        EditorExit::Interrupted => EditorOutcome::Cancelled(None),
        EditorExit::Code(Some(COMMAND_NOT_FOUND_EXIT)) => EditorOutcome::NotFound,
        EditorExit::Code(Some(0)) => {
            let edited = edited
                .with_context(|| format!("read prompt draft back from {}", file.display()))?;
            interpret_edit(original, &edited)
        }
        EditorExit::Code(code) => EditorOutcome::Cancelled(code),
    };
    Ok(EditorSession { outcome, leftover })
}

enum EditorExit {
    Code(Option<i32>),
    /// GUI 编辑器等待期间终端处在普通模式，Ctrl+C 会发 SIGINT 给整个前台
    /// 进程组。接住它当作放弃，而不是让 WillDeep 跟着被杀、终端留在半残状态。
    Interrupted,
}

async fn run_editor(editor: &str, file: &Path, workspace: Option<&Path>) -> Result<EditorExit> {
    let mut command = editor_process(editor, file)?;
    if let Some(workspace) = workspace.filter(|path| path.is_dir()) {
        command.current_dir(workspace);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(EditorExit::Code(Some(COMMAND_NOT_FOUND_EXIT)));
        }
        Err(error) => return Err(error).with_context(|| format!("launch editor `{editor}`")),
    };
    tokio::select! {
        status = child.wait() => {
            let status = status.with_context(|| format!("wait for editor `{editor}`"))?;
            Ok(EditorExit::Code(status.code()))
        }
        _ = tokio::signal::ctrl_c() => {
            // 编辑器可能已经先一步退出了，这时 kill 报错无关紧要；放弃的结论不变。
            let _ = child.kill().await;
            Ok(EditorExit::Interrupted)
        }
    }
}

/// 把输入框交给外部编辑器，读回来只填不发。
pub(super) async fn open(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    events: &mut EventStream,
    app: &mut super::App,
    language: crate::i18n::Language,
) -> Result<()> {
    let editor = resolve_editor(|name| std::env::var(name).ok());
    let original = app.input.text().to_owned();
    let workspace = app.workspace.clone();
    let session = edit(term, events, &editor, &original, workspace.as_deref()).await;
    let notice = match session {
        Err(error) => format!(
            "{}: {error:#}",
            language.text(
                "外部编辑器出错",
                "External editor failed",
                "外部エディタでエラー"
            )
        ),
        Ok(session) => {
            let mut notice = match session.outcome {
                EditorOutcome::Replaced(text) => {
                    app.edit_input(|input| {
                        input.take();
                        input.insert(&text);
                    });
                    language
                        .text(
                            "已从编辑器读回 · Enter 发送",
                            "Loaded from the editor · Enter to send",
                            "エディタから読み込みました · Enter で送信",
                        )
                        .to_owned()
                }
                EditorOutcome::Unchanged => language
                    .text("编辑器里没有改动", "No changes in the editor", "エディタで変更なし")
                    .to_owned(),
                EditorOutcome::Emptied => language
                    .text(
                        "编辑器里清空了内容，按放弃处理，保留原输入",
                        "The draft was emptied in the editor; kept the original prompt",
                        "エディタで空にされたため破棄し、元の入力を残しました",
                    )
                    .to_owned(),
                EditorOutcome::Cancelled(code) => format!(
                    "{}{}",
                    language.text(
                        "编辑已放弃，保留原输入",
                        "Edit cancelled; kept the original prompt",
                        "編集を破棄し、元の入力を残しました",
                    ),
                    code.map(|code| format!(" (exit {code})")).unwrap_or_default()
                ),
                EditorOutcome::NotFound => format!(
                    "{} `{editor}` · {}",
                    language.text("找不到编辑器", "Editor not found", "エディタが見つかりません"),
                    language.text(
                        "设置 WILLDEEP_EDITOR、VISUAL 或 EDITOR；GUI 编辑器要用阻塞写法，如 mate -w",
                        "set WILLDEEP_EDITOR, VISUAL or EDITOR; GUI editors need a waiting form such as mate -w",
                        "WILLDEEP_EDITOR / VISUAL / EDITOR を設定してください。GUI エディタは mate -w など待機する形で",
                    )
                ),
            };
            if let Some(leftover) = session.leftover {
                notice.push_str(&format!(
                    " · {}: {leftover}",
                    language.text(
                        "临时草稿未删除",
                        "Draft file not removed",
                        "一時ファイルを削除できません"
                    )
                ));
            }
            notice
        }
    };
    app.notice = Some(notice);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_editor_follows_willdeep_visual_editor_order() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(
            resolve_editor(env(&[
                ("EDITOR", "vim"),
                ("VISUAL", "mate -w"),
                ("WILLDEEP_EDITOR", "qe -w")
            ])),
            "qe -w"
        );
        assert_eq!(
            resolve_editor(env(&[("EDITOR", "vim"), ("VISUAL", "mate -w")])),
            "mate -w"
        );
        assert_eq!(
            resolve_editor(env(&[("WILLDEEP_EDITOR", "  "), ("EDITOR", "nvim")])),
            "nvim"
        );
        assert_eq!(resolve_editor(env(&[])), FALLBACK_EDITOR);
    }

    #[test]
    fn interpret_edit_strips_trailing_newlines_and_detects_no_change() {
        assert_eq!(interpret_edit("你好", "你好\n"), EditorOutcome::Unchanged);
        assert_eq!(
            interpret_edit("", "  第一行\n\n第二行\n\n"),
            EditorOutcome::Replaced("  第一行\n\n第二行".to_owned())
        );
        assert_eq!(interpret_edit("", "\n"), EditorOutcome::Unchanged);
    }

    #[test]
    fn interpret_edit_treats_clearing_a_draft_as_giving_up() {
        assert_eq!(interpret_edit("草稿", "\n  \n"), EditorOutcome::Emptied);
    }

    #[test]
    fn parse_editor_command_splits_quoted_paths_and_rejects_shell_injection() {
        assert_eq!(
            parse_editor_command("code --wait").unwrap(),
            ("code".to_owned(), vec!["--wait".to_owned()])
        );
        assert_eq!(
            parse_editor_command(
                "\"/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl\" -w --new-window"
            )
            .unwrap(),
            (
                "/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl".to_owned(),
                vec!["-w".to_owned(), "--new-window".to_owned()]
            )
        );
        assert_eq!(
            parse_editor_command("'/tmp/my editor' '+set ft=markdown'").unwrap(),
            (
                "/tmp/my editor".to_owned(),
                vec!["+set ft=markdown".to_owned()]
            )
        );
        for invalid in [
            "",
            "   ",
            "\"\"",
            "vim 'unterminated",
            "vim \"unterminated",
            "vim\nid",
            "vim; id",
            "vim && id",
            "vim || id",
            "vim | cat",
            "printf edited >",
            "vim < /etc/passwd",
            "$(id)",
            "`id`",
        ] {
            assert!(
                parse_editor_command(invalid).is_err(),
                "expected invalid editor command to be rejected: {invalid:?}"
            );
        }
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn editor_command_with_arguments_receives_the_file_path_without_shell() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("willdeep editor {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("draft with space.md");
        std::fs::write(&file, "old").unwrap();

        let fake_editor = dir.join("my editor.sh");
        std::fs::write(
            &fake_editor,
            "#!/bin/sh\nset -eu\nprintf '%s:%s' \"$1\" \"$2\" > \"$3\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_editor, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 带空格的编辑器路径 + 额外参数 + 含空格的草稿路径，全部直接参数化传给进程。
        let command = format!("\"{}\" --mode 'edited value'", fake_editor.display());
        let exit = run_editor(&command, &file, None).await.unwrap();
        assert!(matches!(exit, EditorExit::Code(Some(0))));
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "--mode:edited value"
        );

        let exit = run_editor("false", &file, None).await.unwrap();
        assert!(matches!(exit, EditorExit::Code(Some(1))));
        let exit = run_editor("willdeep-no-such-editor-xyz", &file, None)
            .await
            .unwrap();
        assert!(matches!(
            exit,
            EditorExit::Code(Some(COMMAND_NOT_FOUND_EXIT))
        ));

        // 注入载荷既被解析器拒绝，也绝不会触发任何额外命令。
        let marker = dir.join("pwned");
        for payload in [
            format!("true; touch \"{}\"", marker.display()),
            format!("true && touch \"{}\"", marker.display()),
            format!("$(touch \"{}\")", marker.display()),
            format!("`touch \"{}\"`", marker.display()),
            format!("printf pwn > \"{}\"", marker.display()),
        ] {
            assert!(run_editor(&payload, &file, None).await.is_err());
            assert!(
                !marker.exists(),
                "shell injection payload executed: {payload}"
            );
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
