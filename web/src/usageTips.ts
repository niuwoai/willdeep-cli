import type { Language } from "./i18n";

export const USAGE_TIPS_STORAGE_KEY = "willdeep.web.usage-tips.enabled";

export const USAGE_TIP_INITIAL_DELAY_MS = 6_000;
export const USAGE_TIP_VISIBLE_MS = 12_000;
export const USAGE_TIP_QUIET_MS = 38_000;

type TipEntry = Record<Language, string>;

const WEB_TIPS: readonly TipEntry[] = [
  {
    "zh-CN": "输入 @ 可引用文件、内置角色或外部执行器（@agy / @codex / @claude）",
    en: "Type @ to reference files, built-in roles, or external executors (@agy / @codex / @claude)",
    ja: "@ でファイル・内蔵ロール・外部エグゼキュータ（@agy / @codex / @claude）を参照できます",
  },
  {
    "zh-CN": "输入 $ 可搜索并调用技能，将常用工作流直接注入本次提示词",
    en: "Type $ to search and invoke a skill directly in your prompt",
    ja: "$ を入力するとスキルを検索してプロンプトに呼び出せます",
  },
  {
    "zh-CN": "输入 / 可快速调用命令，例如 /model 切模型、/permissions 调权限",
    en: "Type / for quick commands such as /model and /permissions",
    ja: "/ で /model や /permissions などのコマンドを素早く実行できます",
  },
  {
    "zh-CN": "按 ⌘/Ctrl+Enter 可将下一条指令先入队，当前轮次结束后自动接续",
    en: "Press ⌘/Ctrl+Enter to queue your next prompt to run after this turn",
    ja: "⌘/Ctrl+Enter で次の指示をキューに追加し、完了後に自動で続行できます",
  },
  {
    "zh-CN": "支持直接粘贴截图或拖入文件作为附件；在 TUI 里还可以用 ! 直接跑 Shell 命令",
    en: "Paste screenshots or attach files directly; in the TUI you can also prefix with ! to run shell commands",
    ja: "スクリーンショットの貼り付けやファイル添付に対応。TUI では ! でシェルコマンドも実行できます",
  },
];

export function loadUsageTipsEnabled(): boolean {
  try {
    return localStorage.getItem(USAGE_TIPS_STORAGE_KEY) !== "0";
  } catch {
    return true;
  }
}

export function saveUsageTipsEnabled(enabled: boolean): void {
  try {
    localStorage.setItem(USAGE_TIPS_STORAGE_KEY, enabled ? "1" : "0");
  } catch {
    // Ignore restricted storage environments.
  }
}

export function usageTipPrefix(language: Language): string {
  if (language === "zh-CN") return "└ 提示：";
  if (language === "ja") return "└ ヒント：";
  return "└ Tip: ";
}

export function usageTipByIndex(index: number, language: Language): string {
  const safeIndex = ((index % WEB_TIPS.length) + WEB_TIPS.length) % WEB_TIPS.length;
  return WEB_TIPS[safeIndex][language];
}

export function usageTipCount(): number {
  return WEB_TIPS.length;
}
