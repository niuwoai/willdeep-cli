// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SessionArtifactsPanel } from "./SessionArtifacts";
import type { Language } from "./i18n";

const imageId = "a04fa597-a2ba-4dd2-9ef5-89a82b396212";
const filmId = "6233e562-09e9-4683-a606-12640a8bdf88";
const image = { id: imageId, kind: "image", width: 1280, height: 720, size: 35872, created: 1765000000000 };
const film = { id: filmId + "/episode-2", kind: "video", order: 2, size: 13004928, created: 1765000001000 };
const manifest = { id: filmId + "/manifest", kind: "manifest", size: 1032, created: film.created };

function page(items: object[], total = items.length, partial = false) {
  return Response.json({ items, total, partial });
}

function open(language: Language = "zh-CN") {
  const client = new QueryClient();
  const close = vi.fn();
  const view = (session: string, busy = false) => <QueryClientProvider client={client}>
    <SessionArtifactsPanel session={session} busy={busy} language={language} onClose={close} />
  </QueryClientProvider>;
  const rendered = render(view("one"));
  return { close, update: (session: string, busy = false) => rendered.rerender(view(session, busy)) };
}

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("uses thumbnails for generated images and never loads video until requested", async () => {
  const fetcher = vi.fn(async () => page([image, film, manifest]));
  vi.stubGlobal("fetch", fetcher);
  const { close } = open();
  const thumbnail = await screen.findByRole("img");
  const imagePath = "/api/sessions/one/artifacts/" + imageId;
  expect(thumbnail.getAttribute("src")).toBe(imagePath + "?thumbnail=true");
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(document.querySelector("video")).toBeNull();
  expect(screen.getByRole("link", { name: /^下载 · 图片/ }).getAttribute("href")).toBe(imagePath + "?download=true");
  fireEvent.click(thumbnail);
  const dialog = screen.getByRole("dialog");
  expect(within(dialog).getByRole("img").getAttribute("src")).toBe(imagePath);
  fireEvent.click(screen.getByRole("button", { name: "关闭预览" }));
  fireEvent.click(screen.getByRole("button", { name: "预览 · 第 2 集" }));
  const video = document.querySelector("video")!;
  expect(video.getAttribute("src")).toBe("/plugin-production/" + film.id + "?session=one");
  expect(video.controls).toBe(true);
  fireEvent.error(video);
  expect(screen.getByRole("alert").textContent).toBe("预览不可用");
  fireEvent.click(screen.getByRole("button", { name: "关闭预览" }));
  expect(screen.getByRole("link", { name: "下载 · 交付清单" }).getAttribute("href"))
    .toBe("/plugin-production/" + manifest.id + "?session=one&download=true");
  fireEvent.keyDown(screen.getByRole("complementary"), { key: "Escape" });
  expect(close).toHaveBeenCalledOnce();
});

it("drops the old image and preview immediately when changing sessions", async () => {
  vi.stubGlobal("fetch", vi.fn(async (url: string) => page(url.includes("/one/") ? [image] : [])));
  const { update } = open("en");
  fireEvent.click(await screen.findByRole("img"));
  expect(screen.getByRole("dialog")).toBeTruthy();
  update("two");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("img")).toBeNull();
  expect(await screen.findByText("No artifacts yet")).toBeTruthy();
});

it("handles missing sessions and refreshes after generation completes", async () => {
  const fetcher = vi.fn()
    .mockResolvedValueOnce(new Response("", { status: 404 }))
    .mockResolvedValueOnce(page([]))
    .mockResolvedValueOnce(page([image]));
  vi.stubGlobal("fetch", fetcher);
  const { update } = open("ja");
  expect(await screen.findByRole("alert")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "成果物を更新" }));
  expect(await screen.findByText("まだ成果物はありません")).toBeTruthy();
  update("one", true);
  update("one");
  expect(await screen.findByRole("img")).toBeTruthy();
});

it("pages through deliveries and de-duplicates items when new files arrive", async () => {
  const fetcher = vi.fn().mockResolvedValueOnce(page([image], 2, true))
    .mockResolvedValueOnce(page([image, film], 2));
  vi.stubGlobal("fetch", fetcher);
  open("en");
  expect(await screen.findByText("Some videos are unavailable.")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Show more" }));
  expect(await screen.findByText("Episode 2")).toBeTruthy();
  expect(fetcher.mock.calls[1][0]).toBe("/api/sessions/one/artifacts?offset=1");
  expect(screen.getAllByRole("img")).toHaveLength(1);
});

it("rejects untrusted media identifiers instead of navigating to them", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => page([{ ...film, id: "../../private" }])));
  open("en");
  expect(await screen.findByRole("alert")).toBeTruthy();
  expect(screen.queryByRole("link")).toBeNull();
  expect(document.querySelector("video")).toBeNull();
});

it("removes stale thumbnails on a failed refresh", async () => {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce(page([image]))
    .mockResolvedValueOnce(new Response("", { status: 404 })));
  open("en");
  await screen.findByRole("img");
  fireEvent.click(screen.getByRole("button", { name: "Refresh artifacts" }));
  await screen.findByRole("alert");
  expect(screen.queryByRole("img")).toBeNull();
  expect(screen.queryByRole("link")).toBeNull();
});
