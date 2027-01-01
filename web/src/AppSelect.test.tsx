// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { AppSelect } from "./AppSelect";

afterEach(cleanup);

function setup() {
  const change = vi.fn();
  const view = render(<form>
    <label>Workspace<AppSelect name="path" onChange={change} required defaultValue="">
      <option value="" disabled>Choose</option>
      <optgroup label="Projects">
        <option>Alpha</option>
        <option disabled>Beta</option>
        <option value="/folder/gamma">Gamma</option>
        <option hidden>Hidden</option>
      </optgroup>
    </AppSelect></label>
    <button type="button">Next</button>
  </form>);
  const field = screen.getByRole<HTMLSelectElement>("combobox", { name: "Workspace" });
  return { field, change, ...view };
}

it("uses the shared menu and preserves form validation, optgroups and change events", () => {
  const { field, change } = setup();
  expect(field.checkValidity()).toBe(false);
  fireEvent.click(field);
  const menu = within(screen.getByRole("listbox", { name: "Workspace" }));
  expect(menu.getByText("Projects")).toBeTruthy();
  expect(menu.queryByText("Hidden")).toBeNull();
  fireEvent.click(menu.getByText("Beta"));
  expect(change).not.toHaveBeenCalled();
  fireEvent.click(menu.getByText("Gamma"));
  expect(change).toHaveBeenCalledTimes(1);
  expect(field.checkValidity()).toBe(true);
  expect(new FormData(field.form!).get("path")).toBe("/folder/gamma");
  expect(screen.queryByRole("listbox")).toBeNull();
});

it("skips disabled rows and commits only on confirmation", () => {
  const { field, change } = setup();
  const key = (key: string) => fireEvent.keyDown(field, { key });
  key("Enter");
  key("ArrowDown");
  expect(field.value).toBe("");
  key("Enter");
  expect(field.value).toBe("/folder/gamma");
  key(" ");
  key("Home");
  key("Escape");
  expect(change).toHaveBeenCalledTimes(1);
  expect(document.activeElement).toBe(field);
  key("ArrowUp");
  key("a");
  key("Enter");
  expect(field.value).toBe("Alpha");
});

it("dismisses on Tab, outside interaction and option updates", async () => {
  const { field, rerender } = setup();
  fireEvent.click(field);
  fireEvent.keyDown(field, { key: "Tab" });
  expect(screen.queryByRole("listbox")).toBeNull();
  fireEvent.click(field);
  fireEvent.pointerDown(screen.getByRole("button"));
  expect(screen.queryByRole("listbox")).toBeNull();
  fireEvent.click(field);
  rerender(<form><label>Workspace<AppSelect><option>New</option></AppSelect></label></form>);
  await Promise.resolve();
  expect(screen.queryByRole("listbox")).toBeNull();
});

it("does not open a disabled field", () => {
  render(<AppSelect disabled><option>Alpha</option></AppSelect>);
  fireEvent.click(screen.getByRole("combobox"));
  expect(screen.queryByRole("listbox")).toBeNull();
});
