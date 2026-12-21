use std::path::{Component, Path};

use crate::subagent::ExternalKind;

pub(super) fn external_kind(name: &str) -> Option<ExternalKind> {
    match name {
        "agy" => Some(ExternalKind::Agy),
        "codex" => Some(ExternalKind::Codex),
        "claude" => Some(ExternalKind::Claude),
        _ => None,
    }
}

fn runtime_clauses(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| {
        matches!(
            character,
            ',' | '，' | '.' | '。' | ';' | '；' | '!' | '！' | '?' | '？' | '\n'
        )
    })
    .map(str::trim)
    .filter(|clause| !clause.is_empty())
}

fn is_negative_clause(clause: &str) -> bool {
    [
        "不要",
        "不允许",
        "禁止",
        "不准",
        "don't",
        "do not",
        "without",
    ]
    .iter()
    .any(|marker| clause.contains(marker))
}

pub(super) fn has_write_intent(text: &str) -> bool {
    runtime_clauses(text).any(|clause| {
        let clause = clause.to_ascii_lowercase();
        if is_negative_clause(&clause) {
            return false;
        }
        [
            "编辑",
            "修改",
            "写入",
            "创建文件",
            "删除文件",
            "提交",
            "推送",
            "发布",
            "edit",
            "modify",
            "write",
            "create file",
            "delete file",
            "commit",
            "push",
            "publish",
        ]
        .iter()
        .any(|marker| clause.contains(marker))
    })
}

pub(super) fn has_command_intent(text: &str) -> bool {
    runtime_clauses(text).any(|clause| {
        let clause = clause.to_ascii_lowercase();
        if is_negative_clause(&clause) {
            return false;
        }
        [
            "运行命令",
            "执行命令",
            "运行 shell",
            "执行 shell",
            "run command",
            "execute command",
            "run shell",
            "execute shell",
            "git log",
            "git status",
            "git diff",
            "git show",
            "查看 git",
            "查看提交",
            "查看日志",
        ]
        .iter()
        .any(|marker| clause.contains(marker))
    })
}

pub(super) fn external_read_files(workspace: &Path, text: &str) -> Vec<String> {
    let mut files = Vec::new();
    for candidate in text.split(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '`' | '"' | '\'' | ',' | '，' | '。' | '、' | '：' | ':' | '(' | ')' | '[' | ']'
            )
    }) {
        if candidate.is_empty() || candidate.len() > 512 {
            continue;
        }
        let path = Path::new(candidate);
        if path.is_absolute()
            || path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
            || !workspace.join(path).is_file()
        {
            continue;
        }
        if !files.iter().any(|file| file == candidate) {
            files.push(candidate.to_owned());
        }
    }
    files
}

pub(super) fn escape_runtime_report(report: &str) -> String {
    report
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
