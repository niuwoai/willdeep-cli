// @vitest-environment jsdom
import { useState } from "react";
import { afterEach, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ModelPoolInput } from "./ModelPoolInput";
import { messages } from "./i18n";

const t = messages["zh-CN"];
afterEach(cleanup);
function Fixture() {
  const [models, setModels] = useState(["private-old"]);
  return <><ModelPoolInput models={models} onChange={setModels} messages={t} /><output>{models.join(" → ")}</output></>;
}
it("appends opaque models in order, ignores duplicates and removes only the selected tag", () => {
  render(<Fixture />);
  const input = screen.getByRole("textbox", { name: t.routingAddModel });
  fireEvent.change(input, { target: { value: " custom/model " } });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(screen.getByRole("status").textContent).toBe("private-old → custom/model");
  fireEvent.change(input, { target: { value: "private-old" } });
  fireEvent.click(screen.getByRole("button", { name: t.routingAddModel }));
  expect(screen.getByRole("status").textContent).toBe("private-old → custom/model");
  fireEvent.click(screen.getByRole("button", { name: `${t.routingRemoveModel}: private-old` }));
  expect(screen.getByRole("status").textContent).toBe("custom/model");
  fireEvent.click(screen.getByRole("button", { name: `${t.routingRemoveModel}: custom/model` }));
  expect(screen.getByRole("status").textContent).toBe("");
});
it("rejects malformed model IDs before changing the list", () => {
  render(<Fixture />);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "界".repeat(86) } });
  fireEvent.click(screen.getByRole("button", { name: t.routingAddModel }));
  expect(screen.getByRole("alert").textContent).toBe(t.routingModelInvalid);
  expect(screen.getByRole("status").textContent).toBe("private-old");
});
