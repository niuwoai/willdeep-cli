// @vitest-environment jsdom
import { ChakraProvider, defaultSystem } from "@chakra-ui/react";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ProjectEditor, ProjectFolderChooser, type FolderCandidate, type ProjectEditorProps, type ProjectSummary, type SaveProject } from "./ProjectEditor";
import { projectEditorMessages } from "./projectEditorMessages";

const t = projectEditorMessages.en;
const existingFolder: ProjectSummary["folders"][number] = {
  id: "3ae38271-b36c-43b5-bda0-2e162fc788cf",
  name: "Source",
  path: "/work/source",
  active: false,
  access: "smart",
  approval_mode_configured: true,
};
const existingProject: ProjectSummary = {
  id: "3db2c0e4-de68-4910-9b8d-4ba8fa0df8a3",
  name: "Product",
  revision: 8,
  folders: [existingFolder],
};
const candidate: FolderCandidate = {
  candidate_id: "02bfc7fb-b85a-4e1a-a5d9-6c7f4c5ac80b",
  name: "Source",
  path: "/canonical/source",
  implicit_project_name: "Old source project",
};

function mount(overrides: Partial<ProjectEditorProps> = {}) {
  const dependencies = {
    prepare: vi.fn<(path: string) => Promise<FolderCandidate>>().mockResolvedValue(candidate),
    save: vi.fn<(payload: SaveProject) => Promise<void>>().mockResolvedValue(undefined),
    close: vi.fn(),
  };
  const user = userEvent.setup();
  render(<ChakraProvider value={defaultSystem}>
    <ProjectEditor project={existingProject} creating={false} language="en" {...dependencies} {...overrides} />
  </ChakraProvider>);
  return { ...dependencies, user };
}

// Tab-order detection needs a layout rectangle, which jsdom does not compute.
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function exposeFocusableElements() {
  vi.spyOn(HTMLElement.prototype, "getClientRects").mockReturnValue({ length: 1 } as DOMRectList);
}

describe("ProjectEditor", () => {
  it("keeps prepared paths out of the draft until trust is confirmed and out of the request until Save", async () => {
    exposeFocusableElements();
    const { user, prepare, save, close } = mount({
      creating: true,
      project: { ...existingProject, name: "", revision: 0 },
    });
    const editor = within(screen.getByRole("dialog", { name: t.createTitle }));
    const path = editor.getByRole("textbox", { name: t.folderPath });
    await waitFor(() => expect(document.activeElement).toBe(path));
    expect(editor.queryByRole("textbox", { name: t.projectName })).toBeNull();
    expect(editor.getByRole<HTMLButtonElement>("button", { name: t.save }).disabled).toBe(true);
    await user.type(editor.getByRole("textbox", { name: t.folderPath }), "/alias/source");
    await user.click(editor.getByRole("button", { name: t.addFolder }));

    const trust = within(await screen.findByRole("alertdialog", { name: t.trustTitle }));
    expect(prepare).toHaveBeenCalledWith("/alias/source");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(trust.getByText(candidate.path)).toBeTruthy();
    expect(trust.getByText(t.mergeImplicit(candidate.implicit_project_name!))).toBeTruthy();
    const cancel = trust.getByRole("button", { name: t.cancel });
    expect(document.activeElement).toBe(cancel);
    await user.click(cancel);

    const add = editor.getByRole("button", { name: t.addFolder });
    expect(document.activeElement).toBe(add);
    expect(editor.getByRole<HTMLInputElement>("textbox", { name: t.folderPath }).value).toBe("/alias/source");
    expect(editor.queryByRole("textbox", { name: t.projectName })).toBeNull();
    expect(editor.queryByText(candidate.path)).toBeNull();
    expect(save).not.toHaveBeenCalled();

    await user.click(add);
    await user.click(await screen.findByRole("button", { name: t.trustFolder }));
    const folderPath = editor.getByRole<HTMLInputElement>("textbox", { name: t.folderPath });
    const name = editor.getByRole<HTMLInputElement>("textbox", { name: t.projectName });
    expect(name.value).toBe(candidate.name);
    expect(document.activeElement).toBe(name);
    expect(name.selectionEnd).toBe(candidate.name.length);
    expect(name.selectionStart).toBe(0);
    expect(folderPath.value).toBe("");
    expect(editor.getByText(candidate.path)).toBeTruthy();
    expect(save).not.toHaveBeenCalled();
    await user.keyboard("My project");
    await user.click(editor.getByRole("button", { name: t.save }));
    expect(save).toHaveBeenCalledExactlyOnceWith({
      name: "My project",
      revision: 0,
      operation_id: expect.stringMatching(/^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/i),
      folders: [{ candidate_id: candidate.candidate_id }],
      confirm_delete: false,
    });
    expect(close).toHaveBeenCalledOnce();
  });

  it("focuses the desktop folder picker and can save the suggested name unchanged", async () => {
    exposeFocusableElements();
    const pickFolder = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce("/alias/source");
    const { user, save } = mount({ creating: true, project: { ...existingProject, name: "" }, pickFolder });
    const browse = screen.getByRole("button", { name: t.browse });
    await waitFor(() => expect(document.activeElement).toBe(browse));
    await user.click(browse);
    expect(screen.queryByRole("textbox", { name: t.projectName })).toBeNull();
    await user.click(browse);
    await user.click(await screen.findByRole("button", { name: t.trustFolder }));
    await user.click(screen.getByRole("button", { name: t.save }));
    expect(save).toHaveBeenCalledWith(expect.objectContaining({ name: candidate.name }));
  });

  it("tracks the first trusted folder until the user edits the suggested name", async () => {
    const { user, prepare } = mount({ creating: true, project: { ...existingProject, name: "" } });
    async function add(folder: string) {
      prepare.mockResolvedValueOnce({ candidate_id: folder, name: folder, path: "/" + folder });
      await user.type(screen.getByRole("textbox", { name: t.folderPath }), "/" + folder);
      await user.click(screen.getByRole("button", { name: t.addFolder }));
      await user.click(await screen.findByRole("button", { name: t.trustFolder }));
    }
    const name = () => screen.getByRole<HTMLInputElement>("textbox", { name: t.projectName });
    await add("First");
    await add("Second");
    expect(name().value).toBe("First");
    await user.click(screen.getByRole("button", { name: t.removeFolder("/First") }));
    expect(name().value).toBe("Second");
    await user.clear(name());
    expect(screen.getByRole<HTMLButtonElement>("button", { name: t.save }).disabled).toBe(true);
    await user.type(name(), "Custom");
    await add("Third");
    await user.click(screen.getByRole("button", { name: t.removeFolder("/Second") }));
    expect(name().value).toBe("Custom");
  });

  it("rejects an alias of a folder already in the draft", async () => {
    const prepare = vi.fn().mockResolvedValue({ ...candidate, path: existingFolder.path });
    const { user, save } = mount({ prepare });
    await user.type(screen.getByRole("textbox", { name: t.folderPath }), "/alias/source");
    await user.click(screen.getByRole("button", { name: t.addFolder }));
    expect((await screen.findByRole("alert")).textContent).toBe(t.duplicateFolder);
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.getAllByText(existingFolder.path)).toHaveLength(1);
    expect(save).not.toHaveBeenCalled();
  });

  it.each([
    { lastFolder: true, title: t.deleteLastFolderTitle },
    { lastFolder: false, title: t.deleteTitle },
  ])("requires separate confirmation for $title", async ({ lastFolder, title }) => {
    const { user, save } = mount();
    expect(screen.getByText(t.folderRetention)).toBeTruthy();
    if (lastFolder) await user.click(screen.getByRole("button", { name: t.removeFolder(existingFolder.path) }));
    const trigger = lastFolder ? t.save : t.deleteProject;
    await user.click(screen.getByRole("button", { name: trigger }));
    const confirmation = within(await screen.findByRole("alertdialog", { name: title }));
    expect(confirmation.getByText(t.deleteDescription(existingProject.name))).toBeTruthy();
    const cancel = confirmation.getByRole("button", { name: t.cancel });
    expect(document.activeElement).toBe(cancel);
    await user.click(cancel);
    expect(document.activeElement).toBe(screen.getByRole("button", { name: trigger }));
    expect(save).not.toHaveBeenCalled();
    expect(screen.queryByText(existingFolder.path) === null).toBe(lastFolder);

    await user.click(screen.getByRole("button", { name: trigger }));
    await user.click(confirmation.getByRole("button", { name: t.deleteProject }));
    expect(save).toHaveBeenCalledExactlyOnceWith({
      name: existingProject.name,
      revision: existingProject.revision,
      operation_id: expect.any(String),
      folders: [],
      confirm_delete: true,
    });
  });

  it("blocks repeated requests and Escape during a save, then retains the draft and operation ID for retry", async () => {
    let rejectRequest!: (reason: Error) => void;
    const request = new Promise<void>((_, reject) => { rejectRequest = reject; });
    const save = vi.fn<(payload: SaveProject) => Promise<void>>()
      .mockReturnValueOnce(request)
      .mockResolvedValueOnce(undefined);
    const { user, close } = mount({ save });
    const name = screen.getByRole<HTMLInputElement>("textbox", { name: t.projectName });
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(screen.getByRole("button", { name: t.save }));
    await user.click(screen.getByRole("button", { name: t.saving }));
    await user.keyboard("{Escape}");
    expect(save).toHaveBeenCalledOnce();
    expect(close).not.toHaveBeenCalled();
    await act(async () => { rejectRequest(new Error("Connection lost")); });
    expect((await screen.findByRole("alert")).textContent).toContain("Connection lost");
    expect(name.value).toBe("Renamed");
    expect(screen.getByText(existingFolder.path)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: t.save }));
    expect(save).toHaveBeenCalledTimes(2);
    expect(save.mock.calls[0][0]).toMatchObject({
      name: "Renamed",
      folders: [{ workspace_id: existingFolder.id }],
      confirm_delete: false,
    });
    expect(save.mock.calls[1][0]).toEqual(save.mock.calls[0][0]);
    expect(close).toHaveBeenCalledOnce();
  });

  it("prepares the native picker path only after the picker returns a selection", async () => {
    const pickFolder = vi.fn<() => Promise<string | null>>().mockResolvedValueOnce(null).mockResolvedValueOnce("/chosen ");
    const { user, prepare, save } = mount({ pickFolder });
    const browse = screen.getByRole("button", { name: t.browse });
    await user.click(browse);
    expect(prepare).not.toHaveBeenCalled();
    expect(screen.queryByRole("textbox", { name: t.folderPath })).toBeNull();
    await user.click(browse);
    expect(await screen.findByRole("alertdialog", { name: t.trustTitle })).toBeTruthy();
    expect(prepare).toHaveBeenCalledExactlyOnceWith("/chosen ");
    await user.click(screen.getByRole("button", { name: t.trustFolder }));
    expect(save).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: t.save }));
    expect(save).toHaveBeenCalledWith(expect.objectContaining({
      name: existingProject.name,
      folders: [{ workspace_id: existingFolder.id }, { candidate_id: candidate.candidate_id }],
    }));
  });
});

it("disambiguates same-named folders by path and returns the selected workspace ID", async () => {
  const user = userEvent.setup();
  const select = vi.fn();
  const close = vi.fn();
  const secondFolder = { ...existingFolder, id: "6a239f37-84ca-4c5b-975c-754142ed42a1", path: "/another/source" };
  render(<ProjectFolderChooser project={{ ...existingProject, folders: [existingFolder, secondFolder] }} language="en" onSelect={select} close={close} />);
  expect(screen.getAllByRole("listitem")).toHaveLength(2);
  await user.click(screen.getByRole("button", { name: `${secondFolder.name} ${secondFolder.path}` }));
  expect(select).toHaveBeenCalledExactlyOnceWith(secondFolder.id);
  await user.click(screen.getByRole("button", { name: t.cancel }));
  expect(close).toHaveBeenCalledOnce();
});
