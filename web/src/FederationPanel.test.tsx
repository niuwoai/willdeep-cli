// @vitest-environment jsdom
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { FederationPanel } from "./FederationPanel";
import { federationText } from "./federationMessages";

const t = federationText("zh-CN");
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("shows the first missing pairing prerequisite and rechecks without creating an invite", async () => {
  const view = { me: { name: "Demo", id: "fixture" }, groups: [], contacts: [],
    enabled: false, intake_enabled: false, invite_base: "", workspace: "", workspace_absolute: false };
  const request = vi.fn(async () => Response.json(view));
  vi.stubGlobal("fetch", request);
  const open = vi.fn();
  render(<QueryClientProvider client={new QueryClient()}>
    <ChakraProvider value={defaultSystem}>
      <FederationPanel language="zh-CN" onOpenSession={vi.fn()} onOpenIntake={open} />
    </ChakraProvider>
  </QueryClientProvider>);
  expect(await screen.findByText(t.intake)).toBeTruthy();
  expect(screen.queryByText(t.invite)).toBeNull();
  fireEvent.click(screen.getByText(t.openIntake));
  expect(open).toHaveBeenCalledOnce();
  view.intake_enabled = true;
  fireEvent.click(screen.getByText(t.recheck));
  expect(await screen.findByText(t.noPublicUrl)).toBeTruthy();
  view.invite_base = "https://example.invalid";
  fireEvent.click(screen.getByText(t.recheck));
  expect(await screen.findByText(t.workspace)).toBeTruthy();
  view.workspace = "/fixture";
  view.workspace_absolute = true;
  fireEvent.click(screen.getByText(t.recheck));
  expect(await screen.findByText(t.disabled)).toBeTruthy();
  view.enabled = true;
  fireEvent.click(screen.getByText(t.recheck));
  expect(await screen.findByText(t.invite)).toBeTruthy();
  expect(screen.queryByText(t.createGroup)).toBeNull();
  expect(request).toHaveBeenCalledTimes(5);
});
