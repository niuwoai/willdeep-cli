import { FolderGit2, FolderPlus } from "lucide-react";
import type { Messages } from "./i18n";
import { WELCOME_PROJECT_PREVIEW } from "./workspaceTree";

type WelcomeProject = { id: string; path: string; name: string };

export function WelcomeProjects<T extends WelcomeProject>({ projects, currentPath, messages, onSelect, onAdd }: {
  projects: readonly T[];
  currentPath: string;
  messages: Messages;
  onSelect: (project: T) => void;
  onAdd: () => void;
}) {
  return <section className="welcome-projects" aria-label={messages.workspace}>
    {projects.length > 0 && <>
      <h3>{messages.recentProjects}</h3>
      <div className="welcome-project-list">
        {projects.slice(0, WELCOME_PROJECT_PREVIEW).map((project) => <button key={project.id} type="button"
          title={project.path} aria-description={project.path} aria-current={project.path === currentPath ? true : undefined}
          onClick={() => onSelect(project)}>
          <FolderGit2 size={15} aria-hidden="true" />
          <span>{project.name}</span>
        </button>)}
      </div>
    </>}
    <button type="button" className="welcome-project-add" onClick={onAdd}>
      <FolderPlus size={16} aria-hidden="true" />{messages.createProject}
    </button>
  </section>;
}
