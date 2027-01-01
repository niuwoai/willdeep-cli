import { Dialog, Portal } from "@chakra-ui/react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import type { Language } from "./i18n";
import { projectEditorMessages } from "./projectEditorMessages";
import { createRequestId } from "./requestId";
import type { WorkspaceSummary } from "./workspaceApprovalApi";
import "./projectEditor.css";

export type ProjectSummary = {
  id: string;
  name: string;
  revision: number;
  folders: WorkspaceSummary[];
};

export type FolderCandidate = {
  candidate_id: string;
  path: string;
  name: string;
  implicit_project_name?: string;
};

type FolderReference = { workspace_id: string } | { candidate_id: string };

export type SaveProject = {
  name: string;
  revision: number;
  operation_id: string;
  folders: FolderReference[];
  confirm_delete: boolean;
};

export type ProjectEditorProps = {
  project: ProjectSummary;
  creating: boolean;
  language: Language;
  prepare: (path: string) => Promise<FolderCandidate>;
  save: (request: SaveProject) => Promise<void>;
  close: () => void;
  pickFolder?: () => Promise<string | null>;
  initialPath?: string;
};

type DraftFolder = FolderReference & { path: string; name: string };
type PendingAction = "picking" | "preparing" | "saving";
type DeleteTrigger = "save" | "delete";
type EditorView = { kind: "edit" } | { kind: "trust"; candidate: FolderCandidate } | { kind: "delete"; trigger: DeleteTrigger };
type FailureKey = "duplicateFolder" | "prepareFailed" | "pickFailed" | "saveFailed" | "deleteFailed";
type Failure = { key: FailureKey; detail?: string };

function failureFrom(key: FailureKey, reason: unknown): Failure {
  return { key, detail: reason instanceof Error ? reason.message.trim() : undefined };
}

export function ProjectEditor({ project, creating, language, prepare, save, close, pickFolder, initialPath }: ProjectEditorProps) {
  const t = projectEditorMessages[language];
  const [editedName, setEditedName] = useState<string | null>(creating && !project.name ? null : project.name);
  const [folders, setFolders] = useState<DraftFolder[]>(() => creating ? [] : project.folders.map((folder) => ({
    workspace_id: folder.id,
    path: folder.path,
    name: folder.name,
  })));
  const [path, setPath] = useState(initialPath ?? "");
  const name = editedName ?? folders[0]?.name ?? "";
  const [view, setView] = useState<EditorView>({ kind: "edit" });
  const [pending, setPending] = useState<PendingAction | null>(null);
  const [failure, setFailure] = useState<Failure | null>(null);
  const pendingRequest = useRef(false);
  const operationIds = useRef(new Map<string, string>());
  const nameInput = useRef<HTMLInputElement>(null);
  const pathInput = useRef<HTMLInputElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  const confirmationCancel = useRef<HTMLButtonElement>(null);
  const returnFocus = useRef<"add" | "path" | "name" | DeleteTrigger | null>(null);
  const nameId = useId();
  const pathId = useId();
  const folderHeadingId = useId();
  const descriptionId = useId();
  const screen = view.kind;
  const isPending = pending !== null;
  const canSave = folders.length ? name.trim().length > 0 : !creating;

  useLayoutEffect(() => {
    if (screen !== "edit") {
      confirmationCancel.current?.focus();
      return;
    }
    const targets = { add: addButton, path: pathInput, name: nameInput, delete: deleteButton, save: saveButton };
    if (returnFocus.current) targets[returnFocus.current].current?.focus();
    if (returnFocus.current === "name") nameInput.current?.select();
    returnFocus.current = null;
  }, [screen]);

  async function addFolder() {
    if (pendingRequest.current || (!pickFolder && !path.trim())) return;
    pendingRequest.current = true;
    setFailure(null);
    let failureKey: FailureKey = pickFolder ? "pickFailed" : "prepareFailed";
    try {
      let selectedPath = path;
      if (pickFolder) {
        setPending("picking");
        const picked = await pickFolder();
        if (picked === null) return;
        selectedPath = picked;
      }
      failureKey = "prepareFailed";
      setPending("preparing");
      const candidate = await prepare(selectedPath);
      if (folders.some((folder) => folder.path === candidate.path)) {
        setFailure({ key: "duplicateFolder" });
        return;
      }
      returnFocus.current = "add";
      setView({ kind: "trust", candidate });
    } catch (reason) {
      setFailure(failureFrom(failureKey, reason));
    } finally {
      pendingRequest.current = false;
      setPending(null);
    }
  }

  function trustFolder(candidate: FolderCandidate) {
    const { candidate_id, path: canonicalPath, name: folderName } = candidate;
    setFolders((current) => current.some((folder) => folder.path === canonicalPath) ? current : [
      ...current, { candidate_id, path: canonicalPath, name: folderName },
    ]);
    setPath("");
    returnFocus.current = creating && !folders.length ? "name" : pickFolder ? "add" : "path";
    setView({ kind: "edit" });
  }

  function removeFolder(index: number) {
    setFolders((current) => current.filter((_, position) => position !== index));
    setFailure(null);
    (pathInput.current ?? addButton.current)?.focus();
  }

  function showDelete(trigger: DeleteTrigger) {
    setFailure(null);
    returnFocus.current = trigger;
    setView({ kind: "delete", trigger });
  }

  function dismiss() {
    if (pendingRequest.current) return;
    if (screen === "edit") close();
    else {
      setFailure(null);
      setView({ kind: "edit" });
    }
  }

  async function submit(confirmDelete: boolean) {
    if (pendingRequest.current || (!confirmDelete && !canSave)) return;
    if (!confirmDelete && !folders.length) {
      showDelete("save");
      return;
    }
    pendingRequest.current = true;
    setPending("saving");
    setFailure(null);
    try {
      const payload: Omit<SaveProject, "operation_id"> = {
        name: confirmDelete ? project.name : name.trim(),
        revision: project.revision,
        folders: confirmDelete ? [] : folders.map((folder) => "workspace_id" in folder
          ? { workspace_id: folder.workspace_id }
          : { candidate_id: folder.candidate_id }),
        confirm_delete: confirmDelete,
      };
      const key = JSON.stringify(payload);
      const operationId = operationIds.current.get(key) ?? createRequestId();
      operationIds.current.set(key, operationId);
      await save({ ...payload, operation_id: operationId });
    } catch (reason) {
      setFailure(failureFrom(confirmDelete ? "deleteFailed" : "saveFailed", reason));
      pendingRequest.current = false;
      setPending(null);
      return;
    }
    close();
  }

  const title = view.kind === "trust" ? t.trustTitle
    : view.kind === "delete" ? (view.trigger === "save" ? t.deleteLastFolderTitle : t.deleteTitle)
    : creating ? t.createTitle : t.editTitle;
  const addLabel = pending === "picking" ? t.picking : pending === "preparing" ? t.checking : pickFolder ? t.browse : t.addFolder;
  const addDisabled = !pickFolder && !path.trim();
  const nameField = <div className="project-editor-field">
    <label htmlFor={nameId}>{t.projectName}</label>
    <input id={nameId} ref={nameInput} value={name} disabled={isPending} required onChange={(event) => {
      setEditedName(event.target.value);
      setFailure(null);
    }} />
  </div>;

  return <Dialog.Root
    open
    placement="center"
    scrollBehavior="inside"
    role={screen === "edit" ? "dialog" : "alertdialog"}
    ids={{ description: descriptionId }}
    initialFocusEl={() => creating ? pathInput.current ?? addButton.current : nameInput.current}
    closeOnEscape={!isPending}
    closeOnInteractOutside={false}
    onOpenChange={({ open }) => { if (!open) dismiss(); }}
  >
    <Portal>
      <Dialog.Backdrop className="project-editor-backdrop" bg="var(--shadow)" />
      <Dialog.Positioner>
        <Dialog.Content className="project-editor" aria-describedby={screen === "edit" ? undefined : descriptionId}>
          <Dialog.Header className="project-editor-header">
            <Dialog.Title className="project-editor-title">{title}</Dialog.Title>
          </Dialog.Header>
          <Dialog.Body className="project-editor-body">
            {view.kind === "edit" && <>
              {!creating && nameField}
              <section className="project-editor-folders" aria-labelledby={folderHeadingId}>
                <h3 id={folderHeadingId}>{t.folders}</h3>
                {folders.length ? <ul className="project-editor-list" role="list">
                  {folders.map((folder, index) => <li className="project-editor-folder" key={"workspace_id" in folder ? folder.workspace_id : folder.candidate_id}>
                    <div className="project-editor-folder-details">
                      <strong>{folder.name}</strong>
                      <span className="project-editor-path" dir="auto">{folder.path}</span>
                    </div>
                    <button type="button" className="project-editor-button" aria-label={t.removeFolder(folder.path)} disabled={isPending} onClick={() => removeFolder(index)}>
                      {t.remove}
                    </button>
                  </li>)}
                </ul> : <p className="project-editor-muted">{creating ? t.emptyDraft : t.emptyEdit}</p>}
                {!creating && folders.length > 0 && <p className="project-editor-muted">{t.folderRetention}</p>}
                {pickFolder ? <button type="button" ref={addButton} className="project-editor-button" aria-disabled={isPending} onClick={() => void addFolder()}>
                  {addLabel}
                </button> : <form className="project-editor-field" onSubmit={(event) => {
                  event.preventDefault();
                  void addFolder();
                }}>
                  <label htmlFor={pathId}>{t.folderPath}</label>
                  <div className="project-editor-path-entry">
                    <input id={pathId} ref={pathInput} className="project-editor-path" value={path} disabled={isPending} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(event) => {
                      setPath(event.target.value);
                      setFailure(null);
                    }} />
                    <button type="submit" ref={addButton} className="project-editor-button" disabled={addDisabled} aria-disabled={isPending || addDisabled}>{addLabel}</button>
                  </div>
                </form>}
              </section>
              {creating && folders.length > 0 && nameField}
            </>}
            {view.kind === "trust" && <div id={descriptionId} className="project-editor-confirmation">
              <p className="project-editor-path project-editor-confirm-path" dir="auto">{view.candidate.path}</p>
              <p>{t.trustOrigin} {t.trustAccess}</p>
              {view.candidate.implicit_project_name !== undefined && <p>{t.mergeImplicit(view.candidate.implicit_project_name)}</p>}
            </div>}
            {view.kind === "delete" && <p id={descriptionId}>{t.deleteDescription(project.name)}</p>}
            {failure && <div className="project-editor-error" role="alert">
              <p>{t[failure.key]}</p>
              {failure.detail && failure.detail !== t[failure.key] && <p>{failure.detail}</p>}
            </div>}
          </Dialog.Body>
          <Dialog.Footer className="project-editor-footer">
            {screen === "edit" && !creating && <button type="button" ref={deleteButton} className="project-editor-button project-editor-button-danger" disabled={isPending} onClick={() => showDelete("delete")}>
              {t.deleteProject}
            </button>}
            <div className="project-editor-actions">
              <button type="button" ref={screen === "edit" ? undefined : confirmationCancel} className="project-editor-button" disabled={isPending} onClick={dismiss}>{t.cancel}</button>
              {view.kind === "edit" && <button type="button" ref={saveButton} className="project-editor-button project-editor-button-primary" disabled={!canSave || pending === "picking" || pending === "preparing"} aria-disabled={!canSave || isPending} onClick={() => void submit(false)}>
                {pending === "saving" ? t.saving : t.save}
              </button>}
              {view.kind === "trust" && <button type="button" className="project-editor-button project-editor-button-primary" onClick={() => trustFolder(view.candidate)}>{t.trustFolder}</button>}
              {view.kind === "delete" && <button type="button" className="project-editor-button project-editor-button-danger" aria-disabled={isPending} onClick={() => void submit(true)}>
                {pending === "saving" ? t.deleting : t.deleteProject}
              </button>}
            </div>
          </Dialog.Footer>
        </Dialog.Content>
      </Dialog.Positioner>
    </Portal>
  </Dialog.Root>;
}

export type ProjectFolderChooserProps = {
  project: ProjectSummary;
  language: Language;
  onSelect: (id: string) => void;
  close: () => void;
};

export function ProjectFolderChooser({ project, language, onSelect, close }: ProjectFolderChooserProps) {
  const t = projectEditorMessages[language];
  const headingId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => { heading.current?.focus(); }, []);

  return <section className="project-folder-chooser" aria-labelledby={headingId}>
    <h2 className="project-editor-title" id={headingId} ref={heading} tabIndex={-1}>{t.chooseSessionFolder}</h2>
    {project.folders.length ? <ul className="project-editor-list" role="list">
      {project.folders.map((folder) => <li key={folder.id}>
        <button type="button" className="project-folder-choice" onClick={() => onSelect(folder.id)}>
          <strong>{folder.name}</strong>
          <span className="project-editor-path" dir="auto">{folder.path}</span>
        </button>
      </li>)}
    </ul> : <p className="project-editor-muted">{t.noSessionFolders}</p>}
    <div className="project-editor-actions">
      <button type="button" className="project-editor-button" onClick={close}>{t.cancel}</button>
    </div>
  </section>;
}
