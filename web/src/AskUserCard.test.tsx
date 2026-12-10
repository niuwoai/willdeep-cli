// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { AskUserCard } from "./AskUserCard";
import { upsertAskUserMessage, type AskUserEntry } from "./askUser";
import { messages } from "./i18n";
import { groupActivityMessages } from "./runActivity";

afterEach(cleanup);
const t = messages["zh-CN"];

describe("AskUserCard", () => {
  it("在同一张卡片内渲染多条问题与用户回答，并保留不同状态", () => {
    const items: AskUserEntry[] = [
      {
        id: "ask-1",
        question: "“关于”独立成左侧标签页后，原来的「帮助」里的版本区块怎么处理?",
        status: "answered",
        answer: "帮助只留帮助，版本进“关于”（推荐）",
      },
      {
        id: "ask-2",
        question: "推荐 App 清单按哪个来源对齐?",
        status: "answered",
        answer: "按 new83d 发布清单（推荐）",
      },
      {
        id: "ask-3",
        question: "是否同步更新文档？",
        status: "pending",
      },
      {
        id: "ask-4",
        question: "需要顺带清理旧配置吗？",
        status: "skipped",
      },
    ];
    const { container } = render(<AskUserCard items={items} messages={t} />);
    expect(container.querySelectorAll(".ask-user-card-item")).toHaveLength(4);
    expect(screen.getByText(items[0].question)).toBeTruthy();
    expect(screen.getByText("帮助只留帮助，版本进“关于”（推荐）")).toBeTruthy();
    expect(screen.getByText(items[1].question)).toBeTruthy();
    expect(screen.getByText("按 new83d 发布清单（推荐）")).toBeTruthy();
    expect(screen.getByText(t.askUserPending)).toBeTruthy();
    expect(screen.getByText(t.askUserSkipped)).toBeTruthy();
  });

  it("连续的 ask_user 消息在流里合并为同一张卡片，并在实时回答后原位更新", () => {
    type Row = { id: string; role: string; content: string; askUsers?: AskUserEntry[] };
    let chat: Row[] = [
      { id: "a1", role: "assistant", content: "另外确认一下范围：" },
      { id: "concise-status", role: "status", content: "" },
    ];
    chat = upsertAskUserMessage(
      chat,
      { id: "call-1", question: "问题一？", status: "pending" },
      (entry) => ({ id: `ask-${entry.id}`, role: "ask_user", content: "", askUsers: [entry] }),
    );
    // 状态行保持在最底
    expect(chat.map((row) => row.role)).toEqual(["assistant", "ask_user", "status"]);

    chat = upsertAskUserMessage(
      chat,
      { id: "call-1", question: "问题一？", status: "answered", answer: "答案一" },
      (entry) => ({ id: `ask-${entry.id}`, role: "ask_user", content: "", askUsers: [entry] }),
    );
    chat = upsertAskUserMessage(
      chat,
      { id: "call-2", question: "问题二？", status: "answered", answer: "答案二" },
      (entry) => ({ id: `ask-${entry.id}`, role: "ask_user", content: "", askUsers: [entry] }),
    );

    const grouped = groupActivityMessages(chat);
    expect(grouped.map((row) => row.role)).toEqual(["assistant", "ask_user", "status"]);
    expect(grouped[1].askUsers).toEqual([
      { id: "call-1", question: "问题一？", status: "answered", answer: "答案一" },
      { id: "call-2", question: "问题二？", status: "answered", answer: "答案二" },
    ]);
  });
});
