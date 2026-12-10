import type { Language } from "./i18n";

const zh = {
  proposed: "等待选择", start: "新开会话", dismiss: "暂不处理", continueHere: "在这里继续", starting: "正在开始…", dismissing: "正在关闭…",
  hint: "这项任务可以在新会话中执行，也可以留在当前会话继续。", continuePrompt: "请在当前会话继续处理：{title}。任务说明：{prompt}", options: "执行选项", model: "模型",
  retry: "重试加载", error: "无法读取子会话提议，请重试。", dependencies: "等待这些任务完成",
  attachments: "将随简报转发 {count} 张图片：{names}",
  crossProject: "跨项目目标目录",
  crossProjectHint: "这项任务将在另一个已授权的项目目录中执行。请确认目标目录无误后再开始。",
  notGit: "非 Git 仓库",
};
const en: typeof zh = {
  proposed: "Choose where to work", start: "New session", dismiss: "Not now", continueHere: "Continue here", starting: "Starting…", dismissing: "Closing…",
  hint: "Work on this task in a new session or continue in this one.", continuePrompt: "Continue this task in the current session: {title}. Brief: {prompt}", options: "Execution options", model: "Model",
  retry: "Retry loading", error: "Could not load child conversation proposals. Try again.", dependencies: "Waits for these tasks",
  attachments: "Forwards {count} image(s) with the brief: {names}",
  crossProject: "Cross-project target directory",
  crossProjectHint: "This task will run in another authorized project directory. Confirm the target before starting.",
  notGit: "not a Git repository",
};
const ja: typeof zh = {
  proposed: "作業先を選択", start: "新しいセッション", dismiss: "後で", continueHere: "ここで続ける", starting: "開始中…", dismissing: "閉じています…",
  hint: "新しいセッションで実行するか、この会話で続けられます。", continuePrompt: "この会話で次のタスクを続けてください：{title}。内容：{prompt}", options: "実行オプション", model: "モデル",
  retry: "再読み込み", error: "子セッションの提案を取得できません。再試行してください。", dependencies: "次のタスクの完了を待機",
  attachments: "説明と一緒に画像を {count} 枚転送します：{names}",
  crossProject: "クロスプロジェクト対象ディレクトリ",
  crossProjectHint: "このタスクは別の承認済みプロジェクトで実行されます。開始する前に対象を確認してください。",
  notGit: "Git リポジトリではありません",
};
export const childProposalText = (language: Language) => language === "zh-CN" ? zh : language === "ja" ? ja : en;
