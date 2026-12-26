import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ComposerReferenceChips, ComposerReferences } from "./ComposerReferences";
import { backspaceDraftReference, editComposerText, EMPTY_COMPOSER_DRAFT, selectDraftReference, serializeComposerDraft, type ComposerDraft, type DraftReference } from "./composerDraft";
import { createRequestId } from "./requestId";
import { useComposerReferences, type Reference } from "./useComposerReferences";
import { Box, Button, Container, Dialog, Flex, Heading, Input, Portal, Text, Textarea, VStack } from "@chakra-ui/react";
import { detectLanguage, messages, type Language, type Messages } from "./i18n";
import { setupText } from "./setupMessages";
import { loadIdentity, renameIdentity, type IdentityView } from "./identityApi";
import { GateSync, notifyGates, observeGates } from "./gateSync";
import type { RuntimeActivity } from "./RuntimeSidebar";
import { SessionAgentTeam, SessionAgentTeamToggle } from "./SessionAgentTeam";
import { attentionMessages } from "./attentionMessages";
import { Markdown } from "./Markdown";
import { StreamingMarkdown } from "./StreamingMarkdown";
import { UserMessage } from "./UserMessage";
import { ChatMessageRow, type MessageMetadata } from "./ChatMessageRow";
import { markdownCopy } from "./markdownCopy";
import { readEventStream } from "./readEventStream";
import { AskUserCard } from "./AskUserCard";
import { upsertAskUserMessage, type AskUserEntry, type AskUserTrace } from "./askUser";
import { ConversationCard, type ConversationItem, type Plan } from "./ConversationCard";
import { SidebarSettings } from "./SidebarSettings";
import { SessionSidebarResize } from "./SessionSidebarResize";
import { QuickSettings } from "./QuickSettings";
import { GoalModeControl } from "./GoalModeControl";
import { applyThemeMode, storedThemeMode, useResolvedColorScheme, type ThemeMode } from "./theme";
import { PluginCenter } from "./PluginCenter";
import { ConfigurationSettings } from "./ConfigurationSettings";
import { BuiltinConfigurationWorkspace } from "./BuiltinConfigurationWorkspace";
import { PluginPage } from "./PluginPage";
import { ScheduleManager } from "./ScheduleManager";
import { IntakeManager } from "./IntakeManager";
import { FederationPanel } from "./FederationPanel";
import { McpPage } from "./McpAccess";
import { CliInstall } from "./CliInstall";
import { McpServers } from "./McpServers";
import { ConversationSchedules } from "./ConversationSchedules";
import { SessionCollaboration } from "./SessionCollaboration";
import { ChildSessions, ChildSessionOrigin } from "./ChildSessions";
import { ChildSessionProposals } from "./ChildSessionProposals";
import { childProposalsKey, useChildProposals } from "./childProposalQueries";
import { useChildTasks } from "./childSessionsQueries";
import { indexChildProposalAnchors } from "./childProposalAnchors";
import type { ChildLink, ChildProposal } from "./childSessionsApi";
import { childProposalText } from "./childProposalMessages";
import { childSessionsText } from "./childSessionsMessages";
import { PermissionsPanel } from "./PermissionsPanel";
import { DesktopUpdateBanner } from "./DesktopUpdateBanner";
import { SmartApprovalTip } from "./SmartApprovalTip";
import { AppToast, UsageTipStrip } from "./UsageTipStrip";
import { useAppToast, useUsageTipsPreference } from "./useAppFeedback";
import { WorkspaceApprovalGuide } from "./WorkspaceApprovalGuide";
import { WorkspaceVerificationBanner } from "./WorkspaceVerificationBanner";
import { isDegradedVerificationStatus, type VerificationIssue, type WorkspaceVerificationStatus } from "./workspaceVerificationApi";
import { needsWorkspaceApproval, useWorkspaceApproval, type WorkspaceEntry } from "./useWorkspaceApproval";
import type { WorkspaceSummary as Workspace } from "./workspaceApprovalApi";
import { ModelPicker } from "./ModelPicker";
import { ReasoningPicker } from "./ReasoningPicker";
import { SharePanel } from "./SharePanel";
import { changeApprovalMode } from "./approvalModeApi";
import { changeModel, ModelFailure as ModelSwitchFailure } from "./modelApi";
import { accessLabel, isDangerousAccess, type WorkspaceAccess } from "./accessModes";
import { permissionsText } from "./permissionsMessages";
import { modelText } from "./modelMessages";
import { scheduleText } from "./scheduleMessages";
import { automationText } from "./automationMessages";
import { PluginRail, type RailSelection } from "./PluginRail";
import { railFromHash, useRailHistory } from "./useRailHistory";
import { PluginSidebar } from "./PluginSidebar";
import { fetchPlugins, isPluginRunnable, orderedDestinations, pluginRevision, type PluginFailureView, type PluginView } from "./plugins";
import { PluginCommandPalette, PluginMenuPopup } from "./PluginMenus";
import { menuEntries, usePluginCommandRunner, type MenuEntry } from "./pluginMenuModel";
import { appendSelectionQuote, CHAT_SELECTION_ACTIONS, composerCommandText, useChatSelection } from "./useChatSelection";
import { writeClipboard } from "./markdownClipboard";
import chatScrollRocket from "./assets/chat-scroll-rocket.png";
import { SfIcon } from "./sfSymbols";
import { replayToolState } from "./replayTools";
import { enqueueButtonState, queueText, runningInputFeedback } from "./queueMessages";
import { Folder, FolderGit2, FolderPlus, ListPlus, CalendarDays, MessageSquare, Search, GitFork, PanelLeft, Pin, Copy, Quote, Plus, Ellipsis, X } from "lucide-react";
import { SessionActionMenu } from "./SessionActionMenu";
import { sessionTree } from "./sessionTree";
import { WelcomeProjects } from "./WelcomeProjects";
import { ProjectEditor, ProjectFolderChooser, type ProjectSummary } from "./ProjectEditor";
import { listProjects as apiListProjects, prepareProjectFolder, saveProject as apiSaveProject, type RuntimeProject } from "./projectApi";
import { groupSessionsByDate, type SessionDateGroup } from "./sessionDates";
import { afterShowMore, listedSessionCount, matchesSessionQuery, orderWorkspaces, PROJECT_CAP, PROJECT_PREVIEW } from "./workspaceTree";
import "./chatWorkspace.css";
import "./runCard.css";
import { RuntimeQueue, IndependentTasks } from "./RuntimeQueue";
import { queueRequest } from "./runtimeQueueApi";
import { RuntimeHumanGates } from "./RuntimeHumanGates";
import { SentAttachments } from "./SentAttachments";
import { AttachmentManager } from "./AttachmentManager";
import { CredentialCenter, CredentialRequests } from "./CredentialCenter";
import { attachmentText } from "./attachmentMessages";
import { COMPOSER_FILE_ACCEPT, ComposerFileError, readComposerFile } from "./composerFileUpload";
import { attachmentError, attachmentPayload, chatBodyFits, draftAttachmentsFit, shouldAttachPastedText, MAX_ATTACHMENTS, MAX_IMAGE_BASE64, type DraftAttachment, type AttachmentPayload } from "./attachmentModel";
import { useInputSuggestion } from "./inputSuggestion";
import { conciseHistory, interruptedReply, narrationDecision, unshownReply, usesShortStyle, type ConciseLine, type ReplyStyle } from "./conciseTurn";
import { formatStepElapsed, groupActivityMessages, needsActivityStrip, turnDividerText, type RunStep, type ThoughtRecord } from "./runActivity";
import { RunCard, ThoughtCard } from "./RunCard";
import { AgentLibrary } from "./AgentLibrary";
import { allowAgentNavigation } from "./agentNavigation";
import { agentText } from "./agentLibraryMessages";
import { RuntimeFailureDetails } from "./RuntimeFailureDetails";
import { runtimeFailureMessage, runtimeFailureReference, type RuntimeFailure } from "./runtimeErrors";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { WorkflowCard } from "./WorkflowCard";
import { cacheWorkflow, workflowFromEvent, type WorkflowRun } from "./workflowApi";
import { SessionArtifactsPanel, SessionArtifactsToggle } from "./SessionArtifacts";
import { DesktopChangesPanel, DesktopChangesToggle, DesktopVersions } from "./DesktopChanges";
import { DesktopMobilePairing } from "./DesktopMobilePairing";
import { useDesktopChanges } from "./useDesktopChanges";
import { checkDesktopUpdates, desktopDraftId, desktopLocation, isDesktop, pickDesktopWorkspace, saveDesktopSelection } from "./desktopHost";
import { desktopText } from "./desktopMessages";

const DESKTOP_PLUGIN_REFRESH_MS = 15_000;
const EMPTY_PLUGINS: PluginView[] = [];
const EMPTY_PLUGIN_FAILURES: PluginFailureView[] = [];

type Session = { id: string; title: string; preview?: string; workspace: string; project_workspace?: string; created_at: number; updated_at: number; pinned_at: number | null; started_by?: string | null; parent_session_id?: string | null; delegation_read_only?: boolean; delegation_detached?: boolean; archived: boolean; active: boolean; active_turn_id: string | null };

/** 谱系行的时间按子会话的创建时间算，不用最后更新时间。 */
function lineageTime(createdAt: number, t: Messages): string {
  const elapsed = Math.max(0, Math.floor(Date.now() / 1000) - createdAt);
  if (elapsed < 60) return t.timeJustNow;
  if (elapsed < 3600) return t.timeMinutesAgo.replace("{count}", String(Math.floor(elapsed / 60)));
  if (elapsed < 86400) return t.timeHoursAgo.replace("{count}", String(Math.floor(elapsed / 3600)));
  return t.timeDaysAgo.replace("{count}", String(Math.floor(elapsed / 86400)));
}
type SessionDetail = { id: string; failure?: RuntimeFailure | null; workspace: string; parent_session_id?: string | null; delegation_read_only?: boolean; delegation_detached?: boolean; messages: ConversationItem[]; goal_statement?: string | null; response_style?: "short" | "detailed" | null; approval_mode?: WorkspaceAccess | null; workspace_access: WorkspaceAccess; model?: string | null; provider_id?: string | null; reasoning_level?: string | null };
type RewindPoint = { step: number; turn_id: string | null; snippet: string; completed_at: number | null; can_restore_workspace: boolean };
type RewindResult = { message_count: number; dropped_turn_ids: string[]; workspace: { restored: string[]; removed: string[]; skipped: string[]; recovery_path: string | null } | null };

/// 把还在跑的那些步骤收尾，并记下各自的耗时。
function settleActiveSteps(steps: RunStep[], now: number): RunStep[] {
  return steps.map((step) => step.status === "active"
    ? { ...step, status: "done" as const, elapsedMs: step.elapsedMs ?? now - step.startedAt }
    : step);
}
type ChatMessage = { id: string; role: ConversationItem["role"] | "activity" | "ask_user" | "divider" | "status"; content: string; steps?: RunStep[]; askUsers?: AskUserEntry[]; thinking?: string; thought?: ThoughtRecord; attachmentReference?: string; plan?: Plan; details?: string[]; concise?: ConciseLine; workflow?: WorkflowRun; model?: string; metadata?: MessageMetadata };
/// 记下了模型名的消息才带这一小行；没记下的什么都不渲染，不用会话当前模型补。
function messageModelLabel(model: string | undefined, t: Messages) {
  const name = model?.trim();
  if (!name) return null;
  return <span className="message-model">{t.messageModel.replace("{model}", name)}</span>;
}

function sessionChat(detail: SessionDetail, t: Messages): ChatMessage[] {
  const chat: ChatMessage[] = [];
  conciseHistory(detail.messages, detail.response_style).forEach((message, index) => {
    const id = `${detail.id}-${index}`;
    const regularTools = (message.tools ?? []).filter((tool) => tool.name !== "ask_user" || !tool.ask_user);
    const askUserEntries: AskUserEntry[] = (message.tools ?? []).flatMap((tool, order) => (
      tool.name === "ask_user" && tool.ask_user ? [{ id: `${id}-ask-${order}`, ...tool.ask_user }] : []
    ));
    // Missing output may be a suspended live request, not an interrupted tool.
    if (regularTools.length) {
      const now = Date.now();
      chat.push({ id: `${id}-tools`, role: "activity", content: "", steps: regularTools.map((tool, order) => ({
        id: `${id}-tool-${order}`,
        ...replayToolState(tool.completed, tool.name, t, tool.detail),
        detail: tool.name === "run_command" ? undefined : tool.detail,
        childProposalId: tool.child_proposal_id,
        startedAt: now,
      })) });
    }
    // 只带工具调用、正文为空的助手消息不再单独占一个气泡；有正文时放在 ask_user 卡片前面，对齐实时流顺序。
    if (message.content || message.plan || message.workflow || message.details?.length) {
      chat.push({
        id, role: message.role, attachmentReference: message.attachment_reference, plan: message.plan, workflow: message.workflow, details: message.details,
        model: message.model, metadata: message.metadata,
        content: `${message.content}${message.attachment_count ? `\n[${message.attachment_count} ${t.attachmentCount}]` : ""}`,
      });
    }
    if (askUserEntries.length) {
      chat.push({ id: `${id}-ask`, role: "ask_user", content: "", askUsers: askUserEntries });
    }
  });
  return chat;
}
/// 长会话只渲染最近这么多轮；更早的留在 chat 里，用户滚到顶再放回来。
const CHAT_WINDOW_ROUNDS = 50;
const CHAT_WINDOW_STEP = 50;
const CHAT_FOLLOW_DISTANCE = 24;
const CHAT_LATEST_BUTTON_DISTANCE = 160;
const CHAT_LOAD_EARLIER_DISTANCE = 800;

function distanceFromBottom(viewport: HTMLElement) {
  return viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight;
}

/** 按「轮」切出渲染窗口：分隔线就是轮次的终点。 */
function windowChat(chat: ChatMessage[], rounds: number): { visible: ChatMessage[]; hiddenRounds: number } {
  const dividers: number[] = [];
  chat.forEach((message, index) => { if (message.role === "divider") dividers.push(index); });
  if (dividers.length <= rounds) return { visible: chat, hiddenRounds: 0 };
  const hiddenRounds = dividers.length - rounds;
  // 分隔线是上一轮的收尾统计，属于被归档的那一轮；窗口从它后面开始。
  return { visible: chat.slice(dividers[hiddenRounds - 1] + 1), hiddenRounds };
}

type Attachment = DraftAttachment;
type ComposerSkill = { identifier: string; name: string; description: string };
type ComposerData = { commands: string[]; skills: ComposerSkill[] };
type Health = { status: string; version: string };
type RuntimeStreamEvent = {
  type: string;
  kind?: string;
  workflow?: WorkflowRun;
  data?: { workflow?: WorkflowRun };
  cursor?: number;
  session_id?: string;
  turn_id?: string;
  text?: string;
  /// 产出这段文字的模型名，只有事件确实带了才有。
  model?: string;
  metadata?: MessageMetadata;
  occurred_at_ms?: number;
  label?: string;
  /// 这一步具体在干什么：命令的前几个词，或 Worker 的职责与标签。服务端已经
  /// 收敛并打码过，前端只负责淡色显示。
  detail?: string;
  id?: string;
  name?: string;
  is_error?: boolean;
  child_proposal_id?: string | null;
  plan_update?: { plan: Plan; replaced: boolean; goal_statement?: string | null } | null;
  ask_user?: AskUserTrace | null;
  message?: string;
  task_id?: string | null;
  reason?: string | null;
  failure_domain?: string | null;
  failure_detail?: string | null;
  status?: string;
  can_read?: boolean;
  can_write?: boolean;
  can_verify?: boolean;
  summary?: string;
  issues?: VerificationIssue[];
  total_issues?: number;
};
type RuntimeFailureReference = { sessionId: string; taskId: string };
const defaultCommands = ["/help", "/goal", "/permissions", "/model", "/compress", "/skills", "/clear", "/short", "/verbose", "/name"];
const lastSessionPrefix = "willdeep.web.last-session.";
const runtimeCursorPrefix = "willdeep.web.runtime-cursor.";
const goalPreferencePrefix = "willdeep.web.goal.";

type GoalPreference = { text: string; enabled: boolean };
function savedGoalPreference(sessionId: string): GoalPreference {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(`${goalPreferencePrefix}${sessionId}`) || "null");
    if (value && typeof value === "object" && "text" in value && "enabled" in value
      && typeof value.text === "string" && typeof value.enabled === "boolean") {
      return { text: value.text, enabled: value.enabled };
    }
  } catch { /* Invalid local state falls back to the default. */ }
  return { text: "", enabled: false };
}

type SkillMention = { start: number; end: number; query: string };
function skillMentionAtCursor(value: string, cursor: number): SkillMention | null {
  const before = value.slice(0, cursor);
  const match = /(?:^|\s)\$([\w-]*)$/.exec(before);
  if (!match) return null;
  const start = match.index + match[0].lastIndexOf("$");
  return { start, end: cursor, query: match[1].toLowerCase() };
}

async function json<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init); const value = await response.json();
  if (!response.ok) throw new Error(value.error ?? response.statusText); return value as T;
}

function loadRuntimeActivity(workspace: string, session: string) {
  const query = new URLSearchParams({ workspace });
  if (session) query.set("session", session);
  return json<RuntimeActivity>(`/api/runtime/activity?${query}`, { cache: "no-store" });
}

async function mutate(url: string, init: RequestInit) {
  const response = await fetch(url, init);
  if (!response.ok) throw new Error((await response.text()) || response.statusText);
}

function nextId(prefix: string) { return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2)}`; }

function clipboardImageFile(clipboard: DataTransfer): File | null {
  const file = Array.from(clipboard.files).find((candidate) => candidate.type.startsWith("image/"));
  if (file) return file;
  for (const item of Array.from(clipboard.items)) {
    if (item.kind !== "file" || !item.type.startsWith("image/")) continue;
    const candidate = item.getAsFile();
    if (candidate) return candidate;
  }
  return null;
}

function runtimeCursorKey(sessionId: string, turnId: string) {
  return `${runtimeCursorPrefix}${sessionId}.${turnId}`;
}

function savedRuntimeCursor(sessionId: string, turnId: string) {
  const value = Number(localStorage.getItem(runtimeCursorKey(sessionId, turnId)) ?? "0");
  return Number.isSafeInteger(value) && value >= 0 ? value : 0;
}

function saveRuntimeCursor(sessionId: string, turnId: string, cursor: number | undefined) {
  if (cursor === undefined || !Number.isSafeInteger(cursor) || cursor < 0) return;
  localStorage.setItem(runtimeCursorKey(sessionId, turnId), String(cursor));
}

function waitForReconnect(delay: number, signal: AbortSignal) {
  return new Promise<void>((resolve) => {
    if (signal.aborted) { resolve(); return; }
    const timer = window.setTimeout(resolve, delay);
    signal.addEventListener("abort", () => { window.clearTimeout(timer); resolve(); }, { once: true });
  });
}

export function App() {
  const workflowClient = useQueryClient();
  const [language, setLanguage] = useState<Language>(detectLanguage); const t = messages[language];
  const desktop = desktopText(language);
  const [projectsHidden, setProjectsHidden] = useState(false);
  const [sidePanel, setSidePanel] = useState<"changes" | "artifacts" | "team" | null>(null);
  const changesOpen = sidePanel === "changes";
  const [theme, setTheme] = useState<ThemeMode>(storedThemeMode);
  const [usageTipsEnabled, handleUsageTipsChange] = useUsageTipsPreference();
  // 主题写在根元素上，样式表按 data-theme 取变量；跟随系统那档不写属性，交给
  // prefers-color-scheme。用 layout effect：它先于所有子组件的 effect 落地，
  // 插件页面在自己的 effect 里读 token 推主题时，拿到的已经是新配色。
  useLayoutEffect(() => { applyThemeMode(theme); }, [theme]);
  const colorScheme = useResolvedColorScheme(theme);
  const [workspace, setWorkspace] = useState("");
  const [workspaceVerification, setWorkspaceVerification] = useState<{ workspace: string; status: WorkspaceVerificationStatus } | null>(null);
  const workspaceRef = useRef("");
  const workspaceDefaultRef = useRef<WorkspaceAccess>("smart");
  const workspaceDraftApprovalRef = useRef<WorkspaceAccess | null>(null);
  const workspaceEntryRevision = useRef(0);
  const initialWorkspaceRequested = useRef(false);
  const skipWorkspaceRestore = useRef(false);
  const workspaceApproval = useWorkspaceApproval(enterWorkspace);
  const workspaces = workspaceApproval.workspaces;
  const [sessions, setSessions] = useState<Session[]>([]); const [sessionId, setSessionId] = useState("");
  const [sessionRelation, setSessionRelation] = useState<{ id: string; parent: string | null; readOnly: boolean; detached: boolean } | null>(null);
  const deepLinkSession = useRef(desktopLocation().session);
  const startupSessions = useQuery({ queryKey: ["sessions", "workspace-entry"], queryFn: () => json<Session[]>("/api/sessions"), enabled: Boolean(deepLinkSession.current) && !initialWorkspaceRequested.current });
  // 项目树的展开与每个项目已加载的条数。默认只展开最近更新的项目，其余收起。
  const [expandedProjects, setExpandedProjects] = useState<Set<string>>(new Set());
  const [moveTarget, setMoveTarget] = useState<Session | null>(null);
  const [moveFailure, setMoveFailure] = useState("");
  const [recentProjects, setRecentProjects] = useState<Record<string, number>>(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem("willdeep-recent-projects") ?? "{}");
      if (!saved || typeof saved !== "object" || Array.isArray(saved)) return {};
      return Object.fromEntries(Object.entries(saved).filter((entry): entry is [string, number] => typeof entry[1] === "number" && Number.isFinite(entry[1])));
    } catch { return {}; }
  });
  const [sessionGrouping, setSessionGrouping] = useState<"project" | "date">(() => localStorage.getItem("willdeep-session-grouping") === "date" ? "date" : "project");
  const [collapsedDates, setCollapsedDates] = useState<Set<SessionDateGroup>>(() => new Set());
  const [showPinned, setShowPinned] = useState(true);
  const sessionSidebarRef = useRef<HTMLDivElement>(null);
  const pinFocus = useRef<{ id: string; previous: Element | null } | null>(null);
  const [projectShown, setProjectShown] = useState<Record<string, number>>({});
  const treeInitialized = useRef(false);
  // 轮询闭包里读得到当前会话，而不必把 sessionId 放进依赖数组重开定时器。
  const sessionIdRef = useRef(sessionId);
  const pendingWorkspaceSession = useRef<{ id: string; workspace: string; turnId: string | null } | null>(null);
  const displayRevisionRef = useRef("");
  useEffect(() => { sessionIdRef.current = sessionId; }, [sessionId]);
  const [sessionSearch, setSessionSearch] = useState("");
  const [loadingSessionId, setLoadingSessionId] = useState("");
  // 搜索查询只在独立弹窗中编辑。
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchSelection, setSearchSelection] = useState(0);
  const [attentionOpen, setAttentionOpen] = useState(false);
  const [mobileSessionsOpen, setMobileSessionsOpen] = useState(false);
  const [skillSearch, setSkillSearch] = useState("");
  const [version, setVersion] = useState("");
  // 这台实例的名字与 UUID。只在回环 Web 上读得到；读到之前先不渲染，免得闪一下占位。
  const [identity, setIdentity] = useState<IdentityView | null>(null);
  const [chat, setChat] = useState<ChatMessage[]>([]);
  const [composerDraft, setComposerDraft] = useState(EMPTY_COMPOSER_DRAFT);
  const { text: prompt, references: draftReferences } = composerDraft;
  const setPrompt = (text: string, caret?: number) => setComposerDraft((draft) => editComposerText(draft, text, caret));
  const composerDraftRef = useRef(composerDraft);
  useLayoutEffect(() => { composerDraftRef.current = composerDraft; }, [composerDraft]);
  const desktopDrafts = useRef(new Map<string, { composer: ComposerDraft; attachments: Attachment[] }>());
  const desktopDraftKey = useRef("");
  const composerScopeRevision = useRef(0);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const fileBatchRef = useRef<AbortController | null>(null);
  const [readingFiles, setReadingFiles] = useState(false);
  useEffect(() => () => {
    fileBatchRef.current?.abort();
    fileBatchRef.current = null;
  }, []);
  const [fileUploadError, setFileUploadError] = useState("");
  // 轮次收尾时要从运行卡片里数工具步，而会话重载会把卡片整个换掉，先照一份镜像。
  const chatRef = useRef<ChatMessage[]>([]);
  useEffect(() => { chatRef.current = chat; }, [chat]);
  // 这条会话的回复风格。缺省即简洁，与提示词侧同一条判定；切它只从下一轮起生效。
  const replyStyleRef = useRef<ReplyStyle>(null);
  // 这条会话里选过的审批档位；`null` 表示跟随工作区策略。档位只存在 Runtime
  // 会话上，核心会话文件里没有，所以只能从会话详情带回来。
  const [approvalMode, setApprovalMode] = useState<WorkspaceAccess | null>(null);
  // 工作区策略，是会话档位的硬上限。以服务端会话详情里的那份为准——那正是
  // 后端在合并档位时用的上限，比从工作区列表自己推更可靠。
  const [workspacePolicy, setWorkspacePolicy] = useState<WorkspaceAccess>("smart");
  // 审批面板由 App 持有开合状态：`/permissions` 命令也要能把面板摊开。
  const [permissionsOpen, setPermissionsOpen] = useState(false);
  const [smartPreviewFor, setSmartPreviewFor] = useState<string | null>(null);
  // 会话当前模型（`None` 表示跟随 Provider 默认）与 `/model` 选择器的开合。
  const [sessionModel, setSessionModel] = useState<string | null>(null);
  const [sessionModelProviderId, setSessionModelProviderId] = useState<string | null>(null);
  const [sessionReasoningLevel, setSessionReasoningLevel] = useState<string | null>(null);
  // 还没建会话时先选好的模型。它不是会话上的设置，只是第一条消息的草稿：
  // 发出去时随请求一起交给服务端，建会话时一次写进去。
  const [draftModel, setDraftModel] = useState<{ model: string; providerId: string } | null>(null);
  const [modelOpen, setModelOpen] = useState(false);
  // 分享面板同理：工具栏一个按钮，开合状态留在 App 里，换会话时收起来。
  const [shareOpen, setShareOpen] = useState(false);
  // 模型和审批档位选完就把弹窗收起来，成功反馈改由这里常驻几秒——
  // 提示若只画在面板里，面板一关就再也看不见，用户会以为没切换成功。
  const [selectionNotice, setSelectionNotice] = useState<string | null>(null);
  const selectionNoticeTimer = useRef<number | undefined>(undefined);
  const showSelectionNotice = useCallback((text: string) => {
    window.clearTimeout(selectionNoticeTimer.current);
    setSelectionNotice(text);
    selectionNoticeTimer.current = window.setTimeout(() => setSelectionNotice(null), 4000);
  }, []);
  useEffect(() => () => window.clearTimeout(selectionNoticeTimer.current), []);
  // 简洁模式还没落进聊天区的最近一段中途文字。轮次收尾时据此去重，中断时补写。
  const conciseLineRef = useRef<ConciseLine | null>(null);
  const [conciseNow, setConciseNow] = useState(() => Date.now());
  const [error, setError] = useState("");
  const [attachments, updateAttachments] = useState<Attachment[]>([]);
  const attachmentsRef = useRef<Attachment[]>([]);
  const setAttachments = useCallback((value: Attachment[] | ((current: Attachment[]) => Attachment[])) => {
    const next = typeof value === "function" ? value(attachmentsRef.current) : value;
    attachmentsRef.current = next; updateAttachments(next);
  }, []);
  const appendAttachment = useCallback((payload: AttachmentPayload, onError = setError) => {
    const reason = attachmentError(payload);
    if (reason) { onError(attachmentText(reason, language)); return; }
    const current = attachmentsRef.current;
    if (current.length >= MAX_ATTACHMENTS) { onError(attachmentText("limit", language)); return; }
    if (!draftAttachmentsFit([...current.map(attachmentPayload), payload])) {
      onError(attachmentText("batchTooLarge", language));
      return;
    }
    setAttachments([...current, { ...payload, id: createRequestId() }]);
  }, [language, setAttachments]);
  const [goal, setGoal] = useState("");
  const [goalEnabled, setGoalEnabled] = useState(false);
  const pendingGoalPreference = useRef<GoalPreference | null>(null);
  const awaitingGoalSubmission = useRef(new Map<string, string>());
  // 目标开关在一轮进行中也会被点。那时 sessionId 这个 state 可能还没跟上
  // sessionIdRef，用 state 判断会把已有会话的目标误存成待建会话的草稿。
  function updateGoalPreference(text: string, enabled: boolean) {
    const preference = { text, enabled };
    setGoal(text);
    setGoalEnabled(enabled);
    const currentSession = sessionIdRef.current;
    if (currentSession) {
      if (text !== savedGoalPreference(currentSession).text) awaitingGoalSubmission.current.set(currentSession, text.trim());
      localStorage.setItem(`${goalPreferencePrefix}${currentSession}`, JSON.stringify(preference));
    } else pendingGoalPreference.current = preference;
  }
  function syncGoalStatement(detail: SessionDetail) {
    const stored = savedGoalPreference(detail.id);
    const statement = detail.goal_statement?.trim();
    const awaiting = awaitingGoalSubmission.current.get(detail.id);
    if (awaiting && statement !== awaiting) return stored;
    if (awaiting && statement === awaiting) awaitingGoalSubmission.current.delete(detail.id);
    if (!statement || stored.text === statement) return stored;
    const next = { ...stored, text: statement };
    localStorage.setItem(`${goalPreferencePrefix}${detail.id}`, JSON.stringify(next));
    return next;
  }
  const [composerCursor, setComposerCursor] = useState(0);
  const [skillSelected, setSkillSelected] = useState(0);
  const [skillPickerDismissed, setSkillPickerDismissed] = useState(false);
  const [setupRequested, setSetupRequested] = useState(() => new URLSearchParams(window.location.search).get("setup") === "1");
  const setup = useQuery({
    queryKey: ["setup"],
    queryFn: ({ signal }) => json<{ ready: boolean }>("/api/setup", { signal }),
    enabled: !setupRequested,
    staleTime: Infinity,
  });
  const showSetup = setupRequested || setup.data?.ready === false;
  const [setupLater, setSetupLater] = useState(false);
  // 首次保存前配置文件可能还不存在。只延后依赖配置的候选请求，不重复进入目录或恢复会话。
  const composerWorkspace = !setup.isPending && !showSetup ? workspace : "";
  const composerQuery = useQuery({
    queryKey: ["composer", composerWorkspace],
    queryFn: ({ signal }) => json<ComposerData>(`/api/composer?workspace=${encodeURIComponent(composerWorkspace)}`, { signal }),
    enabled: Boolean(composerWorkspace),
    refetchOnWindowFocus: false,
  });
  const composer = composerQuery.data ?? { commands: defaultCommands, skills: [] };
  const [runtimeFailure, setRuntimeFailure] = useState<RuntimeFailureReference | null>(null);
  const references = useComposerReferences(composerWorkspace, sessionId, prompt, t.loadFailed, setError);
  const promptRef = useRef<HTMLTextAreaElement>(null);
  function focusComposer(cursor?: number) {
    const field = promptRef.current;
    field?.focus({ preventScroll: true });
    if (cursor !== undefined) field?.setSelectionRange(cursor, cursor);
  }
  function addReference(start: number, end: number, entry: Pick<DraftReference, "kind" | "name" | "value">) {
    setComposerDraft(selectDraftReference(composerDraft, start, end, { ...entry, id: createRequestId() }));
    setComposerCursor(start);
    setSkillPickerDismissed(true);
    references.dismiss();
    requestAnimationFrame(() => focusComposer(start));
  }
  function chooseReference(entry: Reference) {
    if (references.query) addReference(references.query.start, references.query.end, entry);
  }
  function removeReference(id: string) {
    setComposerDraft((draft) => ({ ...draft, references: draft.references.filter((item) => item.id !== id) }));
  }
  const [gateSync] = useState(() => new GateSync());
  const [runtimeActivity, setRuntimeActivity] = useState<RuntimeActivity>({ tools: [], artifacts: [], agents: [], tasks: [], gates: [], attention_count: 0 });
  const visibleHumanGates = runtimeActivity.gates.filter((gate) => runtimeActivity.tasks.some((task) =>
    task.id === gate.task_id && (task.session_id === null || task.session_id === sessionId)));
  const [busy, setBusy] = useState(false); const [activity, setActivity] = useState("");
  const draftSendRequest = useRef<{ fingerprint: string; id: string } | null>(null);
  const pluginSendRequest = useRef<{ fingerprint: string; id: string } | null>(null);
  const queueSubmitting = useRef(false);
  const [submissionNotice, setSubmissionNotice] = useState<{ sessionId: string; text: string } | null>(null);
  useEffect(() => { setSubmissionNotice(null); }, [sessionId]);
  const inputSuggestion = useInputSuggestion();
  // 预测回包时要看「此刻」输入框空不空、有没有新一轮，闭包里的值是发起时的旧值。
  const composerEmptyRef = useRef(true);
  const composerIdleRef = useRef(true);
  useEffect(() => {
    composerEmptyRef.current = !prompt && !attachments.length && !draftReferences.length;
    composerIdleRef.current = composerEmptyRef.current && !busy;
  }, [prompt, attachments.length, draftReferences.length, busy]);
  const abortRef = useRef<AbortController | null>(null);
  const activeRunRef = useRef<string | null>(null);
  const activeTurnRef = useRef<string | null>(null);
  const activeSessionRef = useRef<string | null>(null);
  const pendingDesktopNavigation = useRef<(() => void) | null>(null);
  const [activeRuntimeSessionId, setActiveRuntimeSessionId] = useState("");

  function navigateInDesktop(action: () => void) {
    const observation = abortRef.current;
    if (!observation) {
      action();
      return;
    }
    pendingDesktopNavigation.current = action;
    // Wait for the Runtime to acknowledge new submissions before detaching this client.
    if (activeTurnRef.current) observation.abort();
  }

  useEffect(() => {
    if (busy) return;
    const navigate = pendingDesktopNavigation.current;
    pendingDesktopNavigation.current = null;
    navigate?.();
  }, [busy]);
  function captureSubmission(source: "composer" | "plugin") {
    const fromComposer = source === "composer";
    const outgoingDraft = composerDraft;
    const outgoingAttachments = fromComposer ? attachmentsRef.current : [];
    const revision = composerScopeRevision.current;
    return {
      attachments: outgoingAttachments.map(attachmentPayload),
      hasAttachments: outgoingAttachments.length > 0,
      request: fromComposer ? draftSendRequest : pluginSendRequest,
      accepted: () => {
        if (!fromComposer || composerScopeRevision.current !== revision) return;
        setComposerDraft((current) => current === outgoingDraft ? EMPTY_COMPOSER_DRAFT : current);
        if (attachmentsRef.current === outgoingAttachments) setAttachments([]);
      },
    };
  }

  async function enqueueDraft(override?: string, source: "composer" | "plugin" = "composer") {
    const target = activeSessionRef.current || sessionId;
    // 没有会话就无处可入。不为了入队隐式建一个空会话：那会在历史列表里
    // 留下一条谁也没发过言的记录。
    if (!target) { setError(queueText("enqueueNeedsSession", language)); return; }
    if ((source === "composer" && fileBatchRef.current) || queueSubmitting.current) return;
    const outgoing = captureSubmission(source);
    const content = override ?? (serializeComposerDraft(composerDraft) || (outgoing.hasAttachments ? t.attachmentPrompt : ""));
    if (!content && !outgoing.hasAttachments) return;
    // 空闲时入队要暂缓，否则服务端会在会话空闲的一瞬间把它领走，等于立即发送。
    // 忙时不暂缓：这一轮本来就占着会话，消息按原顺序等它结束。
    const payload = { prompt: content, session_id: target, workspace, language, attachments: outgoing.attachments, defer_until_released: !busy };
    const fingerprint = JSON.stringify(payload);
    const request = outgoing.request.current?.fingerprint === fingerprint ? outgoing.request.current : { fingerprint, id: createRequestId() };
    const body = JSON.stringify({ ...payload, request_id: request.id });
    if (!chatBodyFits(body)) { setError(attachmentText("batchTooLarge", language)); return; }
    outgoing.request.current = request;
    queueSubmitting.current = true;
    const running = busy || selectedSession?.active || activeRuntimeSessionId === target;
    const progress = running || visibleHumanGates.length ? runningInputFeedback(runtimeActivity, target, language).text : "";
    setSubmissionNotice({ sessionId: target, text: [progress, queueText("sending", language)].filter(Boolean).join(" · ") });
    try {
      await queueRequest(`/api/sessions/${encodeURIComponent(target)}/queue`, { method: "POST", headers: { "content-type": "application/json" }, body });
      if (outgoing.request.current === request) outgoing.request.current = null;
      outgoing.accepted();
      setSubmissionNotice({ sessionId: target, text: [progress, queueText("saved", language)].filter(Boolean).join(" · ") });
      setError("");
    } catch (reason) {
      setSubmissionNotice({ sessionId: target, text: [progress, queueText("failed", language)].filter(Boolean).join(" · ") });
      setError(`${t.requestFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
    } finally { queueSubmitting.current = false; }
  }

  const pendingStopRef = useRef(false);
  const loadSessionRef = useRef<(id: string, activeTurnId?: string | null) => Promise<void>>(async () => undefined);
  const chatViewportRef = useRef<HTMLDivElement | null>(null); const followBottomRef = useRef(true);
  const lastChatScrollTopRef = useRef(0);
  const chatContentRef = useRef<HTMLDivElement | null>(null);
  const [showJumpToLatest, setShowJumpToLatest] = useState(false);
  // 只影响渲染的窗口大小；会话数据仍是完整的一份。
  const [chatRounds, setChatRounds] = useState(CHAT_WINDOW_ROUNDS);
  const chatSessionRef = useRef<string | null>(null);
  const pendingChatScroll = useRef<number | null>(null);
  const loadEarlierRef = useRef(false);
  const dividerCountRef = useRef(0);
  const chatWindow = useMemo(() => windowChat(chat, chatRounds), [chat, chatRounds]);
  const visibleChat = chatWindow.visible;
  const hiddenRounds = chatWindow.hiddenRounds;
  const groupedChat = useMemo(() => groupActivityMessages(visibleChat), [visibleChat]);
  function loadEarlierChat() {
    if (loadEarlierRef.current) return;
    loadEarlierRef.current = true;
    const node = chatViewportRef.current;
    if (node) pendingChatScroll.current = node.scrollHeight - node.scrollTop;
    setChatRounds((rounds) => rounds + CHAT_WINDOW_STEP);
  }
  // 放回更早的轮次后把视野钉在原处，别把人甩到底部。
  useLayoutEffect(() => {
    if (pendingChatScroll.current === null) return;
    const node = chatViewportRef.current;
    if (node) {
      node.scrollTop = node.scrollHeight - pendingChatScroll.current;
      lastChatScrollTopRef.current = node.scrollTop;
    }
    pendingChatScroll.current = null;
    loadEarlierRef.current = false;
  }, [visibleChat]);
  const projectQuery = useQuery({ queryKey: ["projects"], queryFn: apiListProjects });
  const [editorTarget, setEditorTarget] = useState<{ project: ProjectSummary; creating: boolean; initialPath?: string } | null>(null);
  const [chooserTarget, setChooserTarget] = useState<RuntimeProject | null>(null);
  const folderPickerReply = useRef<((path: string | null) => void) | null>(null);
  const draftProjectMember = useRef<{ project_id: string; workspace_id: string } | null>(null);
  const projectsWritable = projectQuery.data?.writable === true;
  const pluginsQuery = useQuery({
    queryKey: ["plugins", language],
    queryFn: () => fetchPlugins(language),
    refetchOnWindowFocus: "always",
    refetchInterval: isDesktop ? DESKTOP_PLUGIN_REFRESH_MS : false,
  });
  const plugins = pluginsQuery.data?.plugins ?? EMPTY_PLUGINS;
  const pluginFailures = pluginsQuery.data?.failures ?? EMPTY_PLUGIN_FAILURES;
  const [rail, setRail] = useState<RailSelection>(railFromHash);
  const pluginReviewQuery = useQuery({
    queryKey: ["plugins", language, "review"],
    queryFn: () => fetchPlugins(language, true),
    enabled: rail.kind === "center",
  });
  const scheduleDirtyRef = useRef(false);
  const agentDirtyRef = useRef(false);
  const trackAgentDirty = useCallback((dirty: boolean) => {agentDirtyRef.current = dirty;}, []);
  const [pluginSelectedItem, setPluginSelectedItem] = useState<string | null>(null);
  const [pluginReloadToken, setPluginReloadToken] = useState(0);
  const finishSetup = () => {
    workflowClient.setQueryData(["setup"], { ready: true });
    setSetupRequested(false);
    void workflowClient.invalidateQueries({ queryKey: ["models"] });
    setRail({ kind: "conversation" });
    const url = new URL(window.location.href);
    url.searchParams.delete("setup");
    window.history.replaceState(null, "", `${url.pathname}${url.search}${url.hash}`);
  };

  const { refetch: refetchPlugins } = pluginsQuery;
  const refreshPluginViews = useCallback(() => {
    void refetchPlugins();
    setPluginReloadToken((current) => current + 1);
  }, [refetchPlugins]);

  const pluginEntries = useMemo(() => orderedDestinations(plugins), [plugins]);
  const activePlugin = useMemo(
    () => (rail.kind === "plugin" ? pluginEntries.find((entry) => entry.destination.qualified_id === rail.qualifiedId) : undefined),
    [rail, pluginEntries]
  );
  // 选中的插件被停用或卸载时回到对话，而不是停在一个已经不存在的目的地上。
  // 等首次成功加载后再判断插件是否还可用，避免启动时丢掉直接打开的插件链接。
  useEffect(() => {
    if (rail.kind === "plugin" && pluginsQuery.isSuccess && !activePlugin) setRail({ kind: showSetup ? "center" : "conversation" });
  }, [rail, activePlugin, pluginsQuery.isSuccess, showSetup]);

  const trackScheduleDirty = useCallback((dirty: boolean) => { scheduleDirtyRef.current = dirty; }, []);
  const selectRail = useCallback((next: RailSelection) => {
    if (!allowAgentNavigation(agentDirtyRef.current, language)) return false;
    if (scheduleDirtyRef.current && (rail.kind === "schedules" || rail.kind === "automations")) {
      const prompt = rail.kind === "automations" ? automationText(language)("discardDraft") : scheduleText("discard", language);
      if (!window.confirm(prompt)) return false;
    }
    scheduleDirtyRef.current = false;
    setPluginSelectedItem(null);
    setRail(next);
    return true;
  }, [rail.kind, language]);
  const navigateRail = useRailHistory(rail, selectRail);

  const navigateToDestination = useCallback((qualifiedId: string) => {
    setPluginSelectedItem(null);
    setRail({ kind: "plugin", qualifiedId });
  }, []);

  // 插件的五个菜单贡献点。目的地是主入口，这些是顺手入口——收藏夹与待办
  // 真正的用法是「聊天里选中一句就记下」，而不是先切目的地再手打一遍。
  const [showPalette, setShowPalette] = useState(false);
  const [popup, setPopup] = useState<{ entries: MenuEntry[]; x: number; y: number; args: Record<string, string> } | null>(null);
  const [pluginMenuError, setPluginMenuError] = useState("");
  const runPluginCommand = usePluginCommandRunner(navigateToDestination);
  const paletteEntries = useMemo(() => menuEntries(plugins, "commandPalette"), [plugins]);
  const chatSelectionEntries = useMemo(() => menuEntries(plugins, "chat.selection"), [plugins]);
  const sessionContextEntries = useMemo(() => menuEntries(plugins, "session.context"), [plugins]);
  const composerEntries = useMemo(() => menuEntries(plugins, "composer.more"), [plugins]);
  const chatScope = JSON.stringify([workspace, sessionId, rail.kind]);
  const [chatSelection, setChatSelection] = useChatSelection(chatViewportRef, chatScope);
  const chatScopeRef = useRef(chatScope);
  useLayoutEffect(() => { chatScopeRef.current = chatScope; }, [chatScope]);

  function focusChatViewport() {
    chatViewportRef.current?.focus({ preventScroll: true });
  }

  async function copyChatSelection(text: string) {
    if (document.activeElement?.closest(CHAT_SELECTION_ACTIONS)) focusChatViewport();
    setChatSelection(null);
    let notice = t.copiedCode;
    try {
      await writeClipboard(text);
    } catch {
      notice = t.copyFailed;
    }
    if (chatScopeRef.current === chatScope) showSelectionNotice(notice);
  }

  function addChatSelectionToTask(text: string) {
    const field = promptRef.current;
    if (!field) return;
    const next = appendSelectionQuote(field.value, text);
    setPrompt(next);
    setComposerCursor(next.length);
    references.dismiss();
    setChatSelection(null);
    requestAnimationFrame(() => {
      if (chatScopeRef.current !== chatScope || promptRef.current !== field) return;
      field.focus({ preventScroll: true });
      field.setSelectionRange(next.length, next.length);
      field.scrollTop = field.scrollHeight;
    });
  }

  function scrollChatToBottom(viewport: HTMLElement) {
    viewport.scrollTop = viewport.scrollHeight;
    lastChatScrollTopRef.current = viewport.scrollTop;
  }

  useLayoutEffect(() => {
    const viewport = chatViewportRef.current;
    const content = chatContentRef.current;
    if (!viewport || !content) {
      setShowJumpToLatest(false);
      return;
    }
    const syncLayout = () => {
      if (viewport.dataset.emptyView === "true") return;
      // StreamingMarkdown can grow after the parent chat effect has already run.
      if (followBottomRef.current && distanceFromBottom(viewport) > 0) scrollChatToBottom(viewport);
      setShowJumpToLatest(!followBottomRef.current && distanceFromBottom(viewport) >= CHAT_LATEST_BUTTON_DISTANCE);
    };
    syncLayout();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(syncLayout);
    observer.observe(viewport);
    observer.observe(content);
    return () => observer.disconnect();
  }, [chatScope]);

  function handleChatWheel(event: React.WheelEvent<HTMLDivElement>) {
    if (event.deltaY < 0) followBottomRef.current = false;
  }

  function handleChatScroll() {
    const viewport = chatViewportRef.current;
    if (!viewport || viewport.dataset.emptyView === "true") return;
    const currentTop = viewport.scrollTop;
    const scrollingUp = currentTop < lastChatScrollTopRef.current - 1;
    lastChatScrollTopRef.current = currentTop;
    const distance = distanceFromBottom(viewport);
    const atBottom = !scrollingUp && distance < CHAT_FOLLOW_DISTANCE;
    if (scrollingUp) followBottomRef.current = false;
    else if (atBottom) followBottomRef.current = true;
    else if (distance >= CHAT_FOLLOW_DISTANCE) followBottomRef.current = false;
    setShowJumpToLatest(distance >= CHAT_LATEST_BUTTON_DISTANCE);
    if (!atBottom && currentTop < CHAT_LOAD_EARLIER_DISTANCE && hiddenRounds > 0) loadEarlierChat();
  }

  function jumpToLatestChat() {
    const viewport = chatViewportRef.current;
    if (!viewport) return;
    followBottomRef.current = true;
    scrollChatToBottom(viewport);
    setShowJumpToLatest(false);
    focusChatViewport();
  }

  const runMenuEntry = useCallback(async (entry: MenuEntry, args: Record<string, string> = {}) => {
    setPopup(null);
    setShowPalette(false);
    setChatSelection(null);
    setPluginMenuError("");
    try {
      await runPluginCommand(entry, args);
      // 命令可能改了插件自己的数据，让当前目的地的侧栏与页面重取一次。
      refreshPluginViews();
    } catch (reason) {
      setPluginMenuError(reason instanceof Error ? reason.message : String(reason));
    }
  }, [runPluginCommand, setChatSelection, refreshPluginViews]);


  const popupEntries = popup?.entries.filter((entry) => plugins.some((plugin) =>
    plugin.id === entry.pluginId && isPluginRunnable(plugin) && plugin.commands.some((command) => command.id === entry.commandId),
  )) ?? [];
  useEffect(() => {
    if (popup && popupEntries.length !== popup.entries.length) {
      setPopup((current) => current === popup ? null : current);
    }
  }, [popup, popupEntries.length]);
  const pluginOverlays = <>
    {showPalette && <PluginCommandPalette entries={paletteEntries} messages={t} onRun={(entry) => void runMenuEntry(entry)} onClose={() => setShowPalette(false)} />}
    {popup && popupEntries.length > 0 && <PluginMenuPopup entries={popupEntries} x={popup.x} y={popup.y} onRun={(entry) => void runMenuEntry(entry, popup.args)} onClose={() => setPopup(null)} />}
    {pluginMenuError && <Text className="plugin-error" position="fixed" bottom="3" right="3" zIndex="50" borderRadius="8px" onClick={() => setPluginMenuError("")}>{t.pluginCommandFailed}: {pluginMenuError}</Text>}
  </>;

  useEffect(() => { document.title = isDesktop ? t.appName : t.documentTitle; document.documentElement.lang = language; localStorage.setItem("willdeep.language", language); }, [language, t.appName, t.documentTitle]);
  useEffect(() => { json<Health>("/health").then((value) => setVersion(value.version)).catch(() => setVersion("")); }, []);
  useEffect(() => { loadIdentity().then(setIdentity).catch(() => setIdentity(null)); }, []);
  useEffect(() => {
    const reason = workspaceApproval.query.error ?? startupSessions.error ?? composerQuery.error;
    if (reason) setError(`${t.loadFailed}: ${reason.message}`);
  }, [workspaceApproval.query.error, startupSessions.error, composerQuery.error, t.loadFailed]);
  useEffect(() => {
    if (initialWorkspaceRequested.current || !workspaceApproval.query.isSuccess) return;
    const linkedId = deepLinkSession.current;
    if (linkedId && startupSessions.isPending) return;
    const linked = startupSessions.data?.find((item) => item.id === linkedId);
    const location = desktopLocation();
    const target = workspaces.find((item) => item.path === (linked?.workspace ?? location.workspace)) ?? workspaces[0];
    if (!target) return;
    initialWorkspaceRequested.current = true;
    deepLinkSession.current = null;
    workspaceApproval.requestEntry(target, linked ? { session: { id: linked.id, turnId: linked.active_turn_id } } : { fresh: location.fresh });
  }, [workspaces, workspaceApproval, startupSessions.data, startupSessions.isPending]);
  useEffect(() => {
    if (!workspace) return;
    let active = true;
    const revision = workspaceEntryRevision.current;
    const skipRestore = skipWorkspaceRestore.current;
    skipWorkspaceRestore.current = false;
    abortRef.current?.abort();
    sessionIdRef.current = "";
    setSessionId("");
    setLoadingSessionId("");
    setChat([]);
    // 新会话使用此目录已选的审批值；恢复后再取会话自身的覆盖值。
    setApprovalMode(workspaceDraftApprovalRef.current);
    setWorkspacePolicy(workspaceDefaultRef.current);
    setPermissionsOpen(false);
    setSessionModel(null); setSessionModelProviderId(null); setSessionReasoningLevel(null);
    setDraftModel(null);
    setModelOpen(false);
    setShareOpen(false);
    setGoal("");
    setGoalEnabled(false);
    pendingGoalPreference.current = null;
    setRuntimeFailure(null);
    setShowArchived(false);
    json<Session[]>("/api/sessions").then((values) => {
      if (!active || revision !== workspaceEntryRevision.current) return;
      setSessions(values);
      if (skipRestore) return;
      const available = values.filter((item) => item.workspace === workspace && !item.archived);
      const remembered = localStorage.getItem(`${lastSessionPrefix}${workspace}`);
      const pending = pendingWorkspaceSession.current;
      const candidate = pending?.workspace === workspace ? values.find((item) => item.id === pending.id) : available.find((item) => item.id === remembered) ?? available.find((item) => item.active);
      if (pending?.workspace === workspace) pendingWorkspaceSession.current = null;
      if (candidate) void loadSessionRef.current(candidate.id, pending?.workspace === workspace ? pending.turnId ?? candidate.active_turn_id : candidate.active_turn_id);
    }).catch((reason: Error) => { if (active) setError(`${t.loadFailed}: ${reason.message}`); });
    return () => { active = false; };
  }, [workspace, t.loadFailed]);
  useEffect(() => {
    if (!workspace) { setRuntimeActivity({ tools: [], artifacts: [], agents: [], tasks: [], gates: [], attention_count: 0 }); return; }
    let active = true;
    // Activity and session history can finish independently. A slow or failed
    // history read must not keep a resolved attention item on screen.
    let activityInFlight = false;
    let historyInFlight = false;
    const refresh = () => {
      const requestedSession = sessionIdRef.current;
      if (!activityInFlight) {
        activityInFlight = true;
        const ticket = gateSync.request();
        void loadRuntimeActivity(workspace, requestedSession)
          .then(runtime => {
            if (!active || workspace !== workspaceRef.current || requestedSession !== sessionIdRef.current) return;
            const current = gateSync.snapshot(ticket, runtime);
            if (current) setRuntimeActivity(current);
          })
          .catch(() => undefined)
          .finally(() => { activityInFlight = false; });
      }
      if (historyInFlight) return;
      historyInFlight = true;
      return json<Session[]>("/api/sessions")
        .then(async (currentSessions) => {
          if (!active || workspace !== workspaceRef.current || requestedSession !== sessionIdRef.current) return;
          setSessions(currentSessions);
          const visible = currentSessions.find((item) => item.id === sessionIdRef.current);
          const revision = visible ? `${visible.id}:${visible.updated_at}:${t.attachmentCount}` : "";
          if (!visible || activeRunRef.current || displayRevisionRef.current === revision) return;
          const requestRevision = workspaceEntryRevision.current;
          const detail = await json<SessionDetail>(`/api/sessions/${encodeURIComponent(visible.id)}`);
          if (active && requestRevision === workspaceEntryRevision.current && detail.workspace === workspaceRef.current && sessionIdRef.current === visible.id && !activeRunRef.current) {
            displayRevisionRef.current = revision;
            if (!pendingGoalPreference.current) {
              const preference = syncGoalStatement(detail);
              setGoal(preference.text);
              setGoalEnabled(preference.enabled);
            }
            setChat(sessionChat(detail, t));
          }
        })
        .catch(() => undefined)
        .finally(() => { historyInFlight = false; });
    };
    const stop = observeGates(() => void refresh());
    void refresh(); const timer = window.setInterval(refresh, 2000);
    return () => { active = false; stop(); window.clearInterval(timer); };
  }, [workspace, t, gateSync]);
  useLayoutEffect(() => {
    const viewport = chatViewportRef.current;
    if (!viewport) return;
    if (viewport.dataset.emptyView === "true") {
      viewport.scrollTop = 0;
      lastChatScrollTopRef.current = 0;
      setShowJumpToLatest(false);
      return;
    }
    if (!followBottomRef.current) return;
    if (distanceFromBottom(viewport) > 0) scrollChatToBottom(viewport);
    setShowJumpToLatest(false);
  }, [chat, activity, chatScope]);
  // 状态行的已运行时长每秒跳一格。没有状态行时不转定时器。
  useEffect(() => {
    if (!chat.some((message) => message.role === "status")) return undefined;
    const timer = window.setInterval(() => setConciseNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [chat]);

  const [showArchived, setShowArchived] = useState(false);
  const sessionQuery = sessionSearch.trim().toLowerCase();
  const searching = sessionQuery.length > 0;
  const searchInput = useRef<HTMLInputElement>(null);
  // 搜索只在弹窗里进行，跨所有项目，最多显示 50 条。
  const searchResults = () => sessions
    .filter((item) => !item.archived && matchesSessionQuery(item, sessionQuery))
    .sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0) || b.updated_at - a.updated_at)
    .slice(0, 50);
  const { pinnedSessions, historySessions } = useMemo(() => {
    const pinnedSessions: Session[] = [];
    const historySessions: Session[] = [];
    for (const item of sessions) {
      if (item.archived) continue;
      (item.pinned_at != null ? pinnedSessions : historySessions).push(item);
    }
    pinnedSessions.sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0) || b.updated_at - a.updated_at);
    return { pinnedSessions, historySessions };
  }, [sessions]);

  const projects = useMemo(() => {
    const catalog = projectQuery.data?.projects;
    // 旧服务端没有项目接口时仍可显示原工作区；成功返回的空项目列表不可回填。
    return Array.isArray(catalog) ? catalog : workspaces.map((folder) => ({ id: folder.id, name: folder.name, revision: 0, folders: [folder] }));
  }, [projectQuery.data, workspaces]);
  const projectsByPath = useMemo(() => new Map(projects.flatMap((project) =>
    project.folders.map((folder) => [folder.path, project] as const))), [projects]);
  const projectGroup = useCallback((path: string, destination?: string) =>
    (destination ? projectsByPath.get(destination)?.id : undefined) ?? projectsByPath.get(path)?.id,
  [projectsByPath]);

  const { projectSessions, projectPinnedCounts } = useMemo(() => {
    const projectSessions = new Map<string, Session[]>();
    const projectPinnedCounts = new Map<string, number>();
    for (const item of [...historySessions, ...pinnedSessions]) {
      const groupId = projectGroup(item.workspace, item.project_workspace) ?? "";
      if (item.pinned_at != null) {
        projectPinnedCounts.set(groupId, (projectPinnedCounts.get(groupId) ?? 0) + 1);
      } else {
        const group = projectSessions.get(groupId) ?? [];
        group.push(item);
        projectSessions.set(groupId, group);
      }
    }
    for (const group of projectSessions.values()) group.sort((a, b) => b.updated_at - a.updated_at);
    return { projectSessions, projectPinnedCounts };
  }, [historySessions, pinnedSessions, projectGroup]);
  useLayoutEffect(() => {
    const pending = pinFocus.current;
    if (!pending) return;
    pinFocus.current = null;
    // Pinning moves the row to a different list and unmounts its original menu trigger.
    const active = document.activeElement;
    if (active !== document.body && active !== pending.previous) return;
    const sidebar = sessionSidebarRef.current;
    const rows = sidebar?.querySelectorAll<HTMLElement>("[data-sidebar-session-id]");
    const row = rows && Array.from(rows).find((item) => item.dataset.sidebarSessionId === pending.id);
    const target = row?.querySelector<HTMLButtonElement>(".session-menu-trigger")
      ?? sidebar?.querySelector<HTMLButtonElement>('.session-grouping button[aria-pressed="true"]');
    target?.focus();
  }, [sessions]);
  const projectLatest = useMemo(() => {
    const latest = new Map<string, number>();
    for (const item of sessions) {
      const id = projectGroup(item.workspace, item.project_workspace);
      if (id) latest.set(id, Math.max(latest.get(id) ?? 0, item.updated_at * 1000));
    }
    for (const [path, visited] of Object.entries(recentProjects)) {
      const id = projectGroup(path);
      if (id) latest.set(id, Math.max(latest.get(id) ?? 0, visited));
    }
    return latest;
  }, [sessions, recentProjects, projectGroup]);
  const orderedProjects = useMemo(() => orderWorkspaces(projects.flatMap((project) => {
    const first = project.folders[0];
    return first ? [{ ...project, path: first.path, latest: projectLatest.get(project.id) ?? 0 }] : [];
  })), [projects, projectLatest]);
  const localDay = new Date().setHours(0, 0, 0, 0);
  const datedSessions = useMemo(() => sessionGrouping === "date"
    ? groupSessionsByDate(historySessions, new Date(localDay), language) : [], [historySessions, localDay, language, sessionGrouping]);
  function changeSessionGrouping(next: "project" | "date") {
    localStorage.setItem("willdeep-session-grouping", next);
    setSessionGrouping(next);
  }
  // 第一次拿到项目名单时只展开最近更新的那个。之后新加进来的项目保持收起。
  useEffect(() => {
    if (treeInitialized.current || projectQuery.isPending || !orderedProjects.length) return;
    treeInitialized.current = true;
    setExpandedProjects(new Set([orderedProjects[0].id]));
  }, [orderedProjects, projectQuery.isPending]);
  const archivedSessions = useMemo(() => {
    return sessions
      .filter((item) => item.archived && item.workspace === workspace)
      .sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0) || b.updated_at - a.updated_at);
  }, [sessions, workspace]);
  const selectedSession = useMemo(() => sessions.find((item) => item.id === sessionId), [sessions, sessionId]);
  const desktopChanges = useDesktopChanges(workspace, sessionId, selectedSession?.updated_at ?? 0, changesOpen);
  const childParentId = selectedSession?.parent_session_id ?? (sessionRelation?.id === sessionId ? sessionRelation.parent : null);
  const childReadOnly = selectedSession?.delegation_read_only ?? (sessionRelation?.id === sessionId && sessionRelation.readOnly);
  const childDetached = selectedSession?.delegation_detached ?? (sessionRelation?.id === sessionId && sessionRelation.detached);
  const canQueryChildProposals = Boolean(sessionId && !childReadOnly && !childDetached);
  const childProposals = useChildProposals(sessionId, canQueryChildProposals);
  const showChildProposals = canQueryChildProposals && (!childParentId || childProposals.data?.can_delegate === true);
  const proposalAnchors = useMemo(() => indexChildProposalAnchors(groupedChat, showChildProposals ? childProposals.data?.proposals ?? [] : [], sessionId), [groupedChat, childProposals.data, sessionId, showChildProposals]);
  const inlineProposalIds = useMemo(() => new Set(proposalAnchors.keys()), [proposalAnchors]);
  const { data: inlineChildTasks } = useChildTasks(sessionId, proposalAnchors.size > 0);
  const continueChildProposalHere = useCallback((proposal: ChildProposal) => {
    if (sessionIdRef.current !== proposal.params.parent_session_id) return;
    const text = childProposalText(language).continuePrompt.replace("{title}", proposal.params.title).replace("{prompt}", proposal.params.prompt);
    setComposerDraft((draft) => draft.text.includes(text) ? draft : editComposerText(draft, `${draft.text.trimEnd()}${draft.text.trim() ? "\n\n" : ""}${text}`));
  }, [language]);
  const liveRunId = busy ? activeRunRef.current : null;
  const canControlWorkflow = identity !== null && workspacePolicy !== "read_only";
  // 草稿和光标可以独立更新，聊天行只随聊天、运行状态和行内操作所需的数据更新。
  const chatRows = useMemo(() => {
    const childTasks = inlineChildTasks?.pages.flatMap((page) => page.tasks) ?? [];
    return groupedChat.map((message, index) => {
      if (message.role === "workflow" && message.workflow) return <WorkflowCard key={message.id} workflow={message.workflow} language={language} messages={t} canControl={canControlWorkflow} />;
      if (message.role === "ask_user" && message.askUsers?.length) return <AskUserCard key={message.id} items={message.askUsers} messages={t} />;
      if (message.role === "system") return <ChatMessageRow key={message.id} role="system" metadata={message.metadata} language={language}>
        <ConversationCard details={message.details} messages={t} />
      </ChatMessageRow>;
      if (message.role === "plan") return <ConversationCard key={message.id} plan={message.plan} details={message.details} messages={t} />;
      if (message.role === "divider") return <Text key={message.id} className="turn-divider">{turnDividerText(message.content, t.yourTurn, index === groupedChat.length - 1)}</Text>;
      if (message.role === "status" && message.concise) return <Text key={message.id} className="concise-status" role="status"><span className="thinking-pulse" aria-hidden="true" />{message.concise.text} · {formatStepElapsed(Math.max(0, conciseNow - message.concise.startedAt))}</Text>;
      if (message.role === "activity") return <Box key={message.id}>
        <RunCard steps={message.steps ?? []} messages={t} afterStep={(step) => {
          const anchor = step.childProposalId ? proposalAnchors.get(step.childProposalId) : undefined;
          if (!anchor || anchor.groupId !== message.id || anchor.stepId !== step.id) return null;
          return <div className="child-proposal-inline">
            <ChildSessionProposals key={anchor.proposal.id} sessionId={sessionId} proposals={[anchor.proposal]}
              tasks={childTasks} language={language} onContinueHere={continueChildProposalHere} />
          </div>;
        }} />
        {message.thought?.text && <ThoughtCard thought={message.thought} messages={t} />}
        {message.content && <ChatMessageRow role="assistant" metadata={message.metadata} language={language}>
          <Box className="message assistant">
            {messageModelLabel(message.model, t)}
            <StreamingMarkdown content={message.content} copy={markdownCopy(t)} language={language} sessionId={sessionId} live={message.id === liveRunId} />
          </Box>
        </ChatMessageRow>}
      </Box>;
      if (message.role !== "assistant" && message.role !== "user") return null;
      return <ChatMessageRow key={message.id} role={message.role} metadata={message.metadata} language={language}>
        <Box className={`message ${message.role}`}>
          {message.role === "assistant" ? <>
            {messageModelLabel(message.model, t)}
            <Markdown content={message.content} copy={markdownCopy(t)} language={language} sessionId={sessionId} />
          </> : <UserMessage key={sessionId} content={message.content} messages={t} onToggle={() => { followBottomRef.current = false; }} />}
          {message.attachmentReference && sessionId && <SentAttachments sessionId={sessionId} reference={message.attachmentReference} language={language} onCopy={item => appendAttachment(attachmentPayload(item))} />}
        </Box>
      </ChatMessageRow>;
    });
  }, [appendAttachment, canControlWorkflow, conciseNow, continueChildProposalHere, groupedChat, inlineChildTasks, language, liveRunId, proposalAnchors, sessionId, t]);
  const hasComposerDraft = Boolean(prompt.trim() || attachments.length || draftReferences.length);
  const ghostSuggestion = inputSuggestion.suggestion && inputSuggestion.suggestion.sessionId === sessionId && !hasComposerDraft && !busy ? inputSuggestion.suggestion.text : null;
  const enqueueButton = enqueueButtonState({ hasDraft: hasComposerDraft, hasSession: Boolean(sessionId) });
  const commandMatches = useMemo(() => {
    const command = composerCommandText(prompt).split(/\s/, 1)[0];
    return command ? composer.commands.filter((item) => item.startsWith(command)).slice(0, 6) : [];
  }, [prompt, composer.commands]);
  const skillMention = skillMentionAtCursor(prompt, composerCursor);
  const skillQuery = skillMention?.query;
  const skillMatches = useMemo(() => {
    if (skillQuery === undefined) return [];
    const query = skillSearch.trim().toLowerCase() || skillQuery;
    return composer.skills.filter((skill) => `${skill.identifier} ${skill.name} ${skill.description}`.toLowerCase().includes(query)).slice(0, 8);
  }, [skillQuery, skillSearch, composer.skills]);
  useEffect(() => { setSkillSelected(0); setSkillSearch(""); setSkillPickerDismissed(false); }, [skillQuery]);
  useEffect(() => { setSkillSelected((current) => Math.min(current, Math.max(0, skillMatches.length - 1))); }, [skillMatches.length]);

  function chooseSkill(skill: ComposerSkill) {
    if (skillMention) addReference(skillMention.start, skillMention.end, { kind: "skill", name: skill.name, value: `$${skill.identifier}` });
  }

  function updateRun(runId: string, updater: (steps: RunStep[]) => RunStep[]) {
    setChat((current) => current.map((message) => message.id === runId ? { ...message, steps: updater(message.steps ?? []) } : message));
  }

  /// 「── 本轮结束 · 总耗时 · 工具 N 次 ──」：与 TUI 同一条分隔线。会话重载
  /// 后运行卡片就没了，所以在重载前算好，重载后再追加。「轮到你」不写进内容，
  /// 只在它还是最后一条时由渲染补上，新输出一来就不再显示。
  function turnDivider(runId: string, startedAt: number | null): ChatMessage {
    const steps = chatRef.current.find((message) => message.id === runId)?.steps ?? [];
    const tools = steps.filter((step) => !step.id.startsWith("turn-"));
    const failed = tools.filter((step) => step.status === "failed").length;
    const parts = [t.turnFinished];
    if (startedAt !== null) parts.push(`${t.totalElapsed} ${formatStepElapsed(Date.now() - startedAt)}`);
    if (tools.length) parts.push(`${t.toolCount.replace("{count}", String(tools.length))}${failed ? t.foldedFailed.replace("{count}", String(failed)) : ""}`);
    return { id: nextId("divider"), role: "divider", content: `── ${parts.join(" · ")} ──` };
  }

  function applySessionDetail(detail: SessionDetail) {
    switchDesktopDraft(detail.workspace, detail.id);
    saveDesktopSelection(detail.workspace, detail.id);
    // 取消是正常的插队/停止控制流，不应从最近一轮状态恢复成持久错误横幅。
    const failure = detail.failure?.message === "turn.cancelled" ? null : detail.failure;
    setError(failure ? runtimeFailureMessage(failure, t) : "");
    setRuntimeFailure(failure ? runtimeFailureReference(failure, detail.id) : null);
    setSessionRelation({ id: detail.id, parent: detail.parent_session_id ?? null, readOnly: detail.delegation_read_only ?? false, detached: detail.delegation_detached ?? false });
    replyStyleRef.current = detail.response_style ?? null;
    setApprovalMode(detail.approval_mode ?? null);
    setWorkspacePolicy(detail.workspace_access);
    setSessionModel(detail.model ?? null);
    setSessionModelProviderId(detail.provider_id ?? null);
    setSessionReasoningLevel(detail.reasoning_level ?? null);
    // 会话已经存在，草稿里的选择要么已经被采纳，要么不再相关。
    setDraftModel(null);
    conciseLineRef.current = null;
    sessionIdRef.current = detail.id;
    setSessionId(detail.id);
    // 请求还没被服务端收下时，用户刚改的目标只活在 state 里。
    // 这时用详情刷新覆盖，会把还没落进 localStorage 的目标冲掉。
    if (!pendingGoalPreference.current) {
      const goalPreference = syncGoalStatement(detail);
      setGoal(goalPreference.text);
      setGoalEnabled(goalPreference.enabled);
    }
    // 换会话才重置窗口；同一个会话的轮询刷新不能把用户展开的历史收回去。
    if (chatSessionRef.current !== detail.id) {
      chatSessionRef.current = detail.id;
      setChatRounds(CHAT_WINDOW_ROUNDS);
      pendingChatScroll.current = null;
      loadEarlierRef.current = false;
      dividerCountRef.current = 0;
    }
    const next = sessionChat(detail, t);
    // 正翻着旧轮次时又完成了一轮：把窗口同步撑大，别让顶上正在看的轮次被抽走。
    const dividers = next.reduce((count, message) => count + (message.role === "divider" ? 1 : 0), 0);
    const gained = Math.max(0, dividers - dividerCountRef.current);
    dividerCountRef.current = dividers;
    if (gained > 0 && hiddenRounds > 0) setChatRounds((rounds) => rounds + gained);
    localStorage.setItem(`${lastSessionPrefix}${workspace}`, detail.id);
    setChat(next);
    followBottomRef.current = true;
  }

  async function applyStreamEvent(event: RuntimeStreamEvent, runId: string) {
    const workflow = workflowFromEvent(event);
    if (workflow) {
      await cacheWorkflow(workflowClient, workflow);
      if (workflow.parent_session_id === sessionIdRef.current || workflow.parent_session_id === activeSessionRef.current) {
        setChat((current) => current.some((item) => item.workflow?.id === workflow.id)
          ? current.map((item) => item.workflow?.id === workflow.id ? { ...item, workflow } : item)
          : [...current, { id: `workflow-${workflow.id}`, role: "workflow", content: "", workflow }]);
      }
      const turnId = event.turn_id || activeTurnRef.current;
      if (turnId) saveRuntimeCursor(workflow.parent_session_id, turnId, event.cursor);
      return { terminal: false as const };
    }
    if (event.type === "submitted" || event.type === "resumed") {
      const nextSessionId = event.session_id || activeSessionRef.current || "";
      const nextTurnId = event.turn_id || activeTurnRef.current;
      setSessionId(nextSessionId);
      if (event.type === "submitted" && nextSessionId && pendingGoalPreference.current) {
        // 仅迁移新会话的草稿，避免旧请求覆盖已有会话中刚修改的目标。
        localStorage.setItem(`${goalPreferencePrefix}${nextSessionId}`, JSON.stringify(pendingGoalPreference.current));
        pendingGoalPreference.current = null;
      }
      setActiveRuntimeSessionId(nextSessionId);
      activeSessionRef.current = nextSessionId || null;
      activeTurnRef.current = nextTurnId || null;
      if (nextSessionId) localStorage.setItem(`${lastSessionPrefix}${workspace}`, nextSessionId);
      if (nextSessionId) {
        if (event.type === "submitted") {
          desktopDrafts.current.delete(desktopDraftKey.current);
          desktopDraftKey.current = desktopDraftId(workspace, nextSessionId);
        }
        saveDesktopSelection(workspace, nextSessionId);
      }
      if (nextSessionId && nextTurnId) saveRuntimeCursor(nextSessionId, nextTurnId, event.cursor);
      if (event.type === "submitted" && pendingStopRef.current && activeTurnRef.current) await stopRemoteTurn(activeTurnRef.current);
      if (pendingDesktopNavigation.current && nextTurnId) abortRef.current?.abort();
      return { terminal: false as const };
    }
    const currentSessionId = event.session_id || activeSessionRef.current;
    const currentTurnId = event.turn_id || activeTurnRef.current;
    if (currentSessionId && currentTurnId) saveRuntimeCursor(currentSessionId, currentTurnId, event.cursor);
    if (event.type === "completed" || event.type === "partial" || event.type === "error") {
      refreshTurnAttention();
    }
    if (event.type === "completed" || event.type === "partial") {
      setChat((current) => current.map((message) => {
        if (message.id !== runId) return message;
        const now = Date.now();
        const thought = message.thought && !message.thought.elapsedMs
          ? { ...message.thought, elapsedMs: now - message.thought.startedAt }
          : message.thought;
        return { ...message, content: "", thinking: "", thought, metadata: undefined };
      }));
      setActiveRuntimeSessionId("");
      activeSessionRef.current = null;
      activeTurnRef.current = null;
      return { terminal: true as const, text: event.text || t.emptyReply };
    }
    if (event.type === "error") {
      if (event.message === "turn.cancelled") {
        setRuntimeFailure(null);
        return { terminal: true as const };
      }
      setRuntimeFailure(currentSessionId ? runtimeFailureReference(event, currentSessionId) : null);
      return { terminal: true as const, error: runtimeFailureMessage(event, t) };
    }
    if (event.type === "assistant_text_delta") {
      // 正文一开始，思维链尾巴就隐藏。模型名只在事件确实带来时才记下，
      // 不拿会话当前的模型填。
      setChat((current) => current.map((message) => {
        if (message.id !== runId) return message;
        const now = Date.now();
        const thought = message.thought && !message.thought.elapsedMs
          ? { ...message.thought, elapsedMs: now - message.thought.startedAt }
          : message.thought;
        const model = event.model?.trim() ? event.model.trim() : message.model;
        const metadata = message.metadata ?? { sent_at_ms: event.occurred_at_ms ?? now };
        return { ...message, content: message.content + (event.text || ""), thinking: "", thought, model, metadata };
      }));
    }
    else if (event.type === "reasoning_delta") {
      setActivity(t.thinking);
      setChat((current) => current.map((message) => {
        if (message.id !== runId) return message;
        const now = Date.now();
        const thought = message.thought ?? { text: "", startedAt: now };
        return { ...message, thinking: "", thought: { ...thought, text: `${thought.text}${event.text || ""}` } };
      }));
    }
    else if (["provider_retry_wait", "subagent_retry_wait", "provider_retry_started", "subagent_retry_started", "runtime_handoff_wait"].includes(event.type)) setActivity(event.label || t.thinking);
    else if (event.type === "thought") {
      const text = (event.text || "").trim();
      const metadata = event.metadata ?? { sent_at_ms: event.occurred_at_ms ?? Date.now() };
      setChat((current) => current.map((message) => message.id === runId && message.content ? { ...message, metadata } : message));
      // 计划围栏两种模式都原位更新卡片，不进状态行，也不落成一段正文。
      if (narrationDecision(replyStyleRef.current, text) === "hold") {
        const startedAt = conciseLineRef.current?.startedAt ?? Date.now();
        conciseLineRef.current = { text, startedAt };
        setChat((current) => {
          const without = current.filter((message) => message.role !== "status");
          return [...without, { id: "concise-status", role: "status", content: "", concise: { text, startedAt } }];
        });
      } else if (narrationDecision(replyStyleRef.current, text) === "append") {
        const model = event.model?.trim() || undefined;
        setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: text, model, metadata }]);
      }
      setActivity(event.text || t.thinking);
    }
    else if (event.type === "turn_started") {
      setChat((current) => current.map((message) => {
        if (message.id !== runId) return message;
        const now = Date.now();
        const thought = message.thought && !message.thought.elapsedMs
          ? { ...message.thought, elapsedMs: now - message.thought.startedAt }
          : message.thought;
        return { ...message, content: "", thinking: "", thought, metadata: undefined };
      }));
      setActivity(event.label || t.thinking);
      const stepId = event.id || `turn-${event.cursor ?? nextId("turn")}`;
      updateRun(runId, (steps) => {
        const now = Date.now();
        const updated = settleActiveSteps(steps, now);
        return updated.some((step) => step.id === stepId) ? updated : [...updated, { id: stepId, label: event.label || t.thinking, status: "active", startedAt: now }];
      });
    }
    else if (event.type === "tool_requested") {
      setActivity(event.label || t.toolRunning);
      const stepId = event.id || `tool-${event.cursor ?? nextId("tool")}`;
      setChat((current) => {
        const settled = current.map((message) => {
          if (message.id !== runId) return message;
          const now = Date.now();
          const thought = message.thought && !message.thought.elapsedMs
            ? { ...message.thought, elapsedMs: now - message.thought.startedAt }
            : message.thought;
          return { ...message, thinking: "", thought };
        });
        if (event.name === "ask_user" && event.ask_user) {
          return upsertAskUserMessage(
            settled,
            { id: stepId, ...event.ask_user },
            (entry) => ({ id: `ask-${entry.id}`, role: "ask_user", content: "", askUsers: [entry] }),
          );
        }
        return settled;
      });
      if (!(event.name === "ask_user" && event.ask_user)) {
        updateRun(runId, (steps) => steps.some((step) => step.id === stepId) ? steps : [...steps, { id: stepId, label: event.label || t.toolRunning, detail: event.detail, status: "active", startedAt: Date.now() }]);
      }
    }
    else if (event.type === "plan_updated" && event.plan_update) {
      const receipt = event.plan_update;
      setChat((current) => {
        const index = current.map((message) => message.role).lastIndexOf("plan");
        if (!receipt.replaced && index >= 0) return current.map((message, position) =>
          position === index ? { ...message, plan: receipt.plan } : message);
        return [...current, { id: `plan-${event.id ?? nextId("plan")}`, role: "plan", content: "", plan: receipt.plan }];
      });
    }
    else if (event.type === "tool_completed") {
      if (!event.is_error && event.name === "update_plan" && event.plan_update) {
        const receipt = event.plan_update;
        setChat((current) => {
          const index = current.map((message) => message.role).lastIndexOf("plan");
          if (!receipt.replaced && index >= 0) return current.map((message, position) =>
            position === index ? { ...message, plan: receipt.plan } : message);
          return [...current, { id: `plan-${event.id ?? nextId("plan")}`, role: "plan", content: "", plan: receipt.plan }];
        });
      }
      setActivity(event.label || (event.is_error ? t.toolFailed : t.toolDone));
      const stepId = event.id || `tool-${event.cursor ?? nextId("tool")}`;
      if (event.name === "ask_user" && event.ask_user) {
        const entry: AskUserEntry = { id: stepId, ...event.ask_user };
        setChat((current) => upsertAskUserMessage(
          current,
          entry,
          (item) => ({ id: `ask-${item.id}`, role: "ask_user", content: "", askUsers: [item] }),
        ));
      } else {
        const childProposalId = !event.is_error && event.name === "start_session" ? event.child_proposal_id ?? undefined : undefined;
        const proposalSession = event.session_id || activeSessionRef.current;
        if (childProposalId && proposalSession) void workflowClient.invalidateQueries({ queryKey: childProposalsKey(proposalSession) });
        updateRun(runId, (steps) => {
          const now = Date.now();
          return steps.some((step) => step.id === stepId)
            ? steps.map((step) => step.id === stepId ? { ...step, label: event.label || step.label, detail: event.detail ?? step.detail, childProposalId: childProposalId ?? step.childProposalId, status: event.is_error ? "failed" : "done", elapsedMs: now - step.startedAt } : step)
            // 没见过 requested 就直接 completed：这一步的耗时无从谈起，留空比编一个 0 好。
            : [...steps, { id: stepId, label: event.label || (event.is_error ? t.toolFailed : t.toolDone), detail: event.detail, childProposalId, status: event.is_error ? "failed" : "done", startedAt: now }];
        });
      }
    }
    else if (event.type === "verification_state_changed") {
      const nextStatus = event.status || "degraded";
      const targetWorkspace = workspaceRef.current;
      if (isDegradedVerificationStatus(nextStatus)) {
        setWorkspaceVerification({
          workspace: targetWorkspace,
          status: {
            status: nextStatus,
            can_read: event.can_read ?? true,
            can_write: event.can_write ?? false,
            can_verify: event.can_verify ?? false,
            summary: event.summary || "",
            issues: Array.isArray(event.issues) ? event.issues : [],
            total_issues: event.total_issues ?? 0,
          },
        });
      } else {
        setWorkspaceVerification((current) => current && current.workspace === targetWorkspace
          ? {
            workspace: targetWorkspace,
            status: {
              status: nextStatus,
              can_read: event.can_read ?? true,
              can_write: event.can_write ?? true,
              can_verify: event.can_verify ?? nextStatus === "ready",
              summary: event.summary || "",
              issues: [],
              total_issues: 0,
            },
          }
          : null);
      }
      setActivity(event.label || t.thinking);
    }
    else if (event.type === "model_request_started") setActivity(event.label || t.waitingModel);
    else setActivity(event.label || event.type);
    return { terminal: false as const };
  }

  /** 轮次没正常收尾：还挂在状态行上的最后一段补写进聊天区，不随状态行一起消失。 */
  function keepInterruptedLine() {
    const text = interruptedReply(conciseLineRef.current);
    conciseLineRef.current = null;
    if (!text) return;
    setChat((current) => [...current.filter((message) => message.role !== "status"), { id: nextId("assistant"), role: "assistant", content: text }]);
  }

  async function stopRemoteTurn(turnId: string) {
    const response = await fetch(`/api/turns/${encodeURIComponent(turnId)}/stop`, { method: "POST" });
    if (!response.ok) throw new Error(await response.text());
    keepInterruptedLine();
    abortRef.current?.abort(); setActivity(t.stopped); setBusy(false); abortRef.current = null; activeTurnRef.current = null; activeSessionRef.current = null;
    setActiveRuntimeSessionId("");
    if (activeRunRef.current) updateRun(activeRunRef.current, (steps) => steps.map((step) => step.status === "active" ? { ...step, label: t.stopped, status: "failed" as const, elapsedMs: Date.now() - step.startedAt } : step));
  }

  async function stop() {
    pendingStopRef.current = true;
    setActivity(t.stopping);
    const turnId = activeTurnRef.current;
    if (!turnId) return;
    try {
      await stopRemoteTurn(turnId);
    } catch (reason) {
      pendingStopRef.current = false;
      setError(`${t.requestFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
    }
  }

  // 轮次正常收尾（completed / partial）后发一次预测；输入框已有内容或附件就不发。
  function requestInputSuggestion(targetSessionId: string, turnId: string | null) {
    // 读 ref 而不是闭包：send() 的闭包里 prompt 还是刚发出去的那句。
    if (!targetSessionId || !composerEmptyRef.current) return;
    void inputSuggestion.request(targetSessionId, turnId, () => composerIdleRef.current && sessionIdRef.current === targetSessionId);
  }

  async function resumeTurn(id: string, turnId: string) {
    if (busy || abortRef.current) return;
    const controller = new AbortController();
    const runId = nextId("resume");
    let cursor = savedRuntimeCursor(id, turnId);
    let terminal = false;
    let terminalError = "";
    let retryDelay = 500;
    abortRef.current = controller;
    activeRunRef.current = runId;
    activeSessionRef.current = id;
    activeTurnRef.current = turnId;
    setActiveRuntimeSessionId(id);
    setBusy(true);
    setActivity(t.reconnecting);
    setChat((current) => [...current, { id: runId, role: "activity", content: "", steps: [] }]);
    try {
      while (!terminal && !controller.signal.aborted) {
        try {
          const response = await fetch(`/api/sessions/${encodeURIComponent(id)}/stream?after=${cursor}&language=${encodeURIComponent(language)}`, { signal: controller.signal, headers: { accept: "text/event-stream" } });
          if (response.status === 409) { terminal = true; refreshTurnAttention(); break; }
          if (!response.ok && response.status >= 400 && response.status < 500) {
            terminalError = `${t.requestFailed}: ${(await response.text()) || t.requestFailed}`;
            terminal = true;
            break;
          }
          await readEventStream<RuntimeStreamEvent>(response, async (event) => {
            if (event.cursor !== undefined) cursor = Math.max(cursor, event.cursor);
            const result = await applyStreamEvent(event, runId);
            if (result.terminal && result.error && event.turn_id) {
              terminal = true;
              terminalError = result.error;
            } else if (result.terminal && result.error) {
              throw new Error(result.error);
            } else if (result.terminal) {
              terminal = true;
            }
            return terminal;
          });
          retryDelay = 500;
        } catch {
          if (controller.signal.aborted) break;
          setActivity(t.reconnecting);
          await waitForReconnect(retryDelay, controller.signal);
          retryDelay = Math.min(retryDelay * 2, 5000);
          continue;
        }
        if (!terminal && !controller.signal.aborted) {
          setActivity(t.reconnecting);
          await waitForReconnect(retryDelay, controller.signal);
          retryDelay = Math.min(retryDelay * 2, 5000);
        }
      }
      updateRun(runId, (steps) => {
        const now = Date.now();
        return steps.map((step) => step.status === "active"
          ? { ...step, status: terminalError ? "failed" as const : "done" as const, elapsedMs: now - step.startedAt }
          : step);
      });
      if (!controller.signal.aborted) {
        // 恢复的轮次不知道开始时间，分隔线只报工具数。
        const divider = turnDivider(runId, null);
        const detail = await json<SessionDetail>(`/api/sessions/${encodeURIComponent(id)}`);
        applySessionDetail(detail);
        setChat((current) => [...current, divider]);
        if (terminalError) setError(terminalError);
        else if (terminal) requestInputSuggestion(detail.id, turnId);
      }
      await refreshSessions();
    } finally {
      if (abortRef.current === controller) abortRef.current = null;
      if (activeRunRef.current === runId) activeRunRef.current = null;
      if (activeTurnRef.current === turnId) activeTurnRef.current = null;
      if (activeSessionRef.current === id) activeSessionRef.current = null;
      setActiveRuntimeSessionId("");
      pendingStopRef.current = false;
      setBusy(false);
      setActivity("");
    }
  }

  function requestWorkspaceEntry(target: Workspace, entry: WorkspaceEntry = {}) {
    ++workspaceEntryRevision.current;
    workspaceApproval.requestEntry(target, entry);
  }

  function cancelWorkspaceEntry() {
    ++workspaceEntryRevision.current;
    setLoadingSessionId("");
    workspaceApproval.cancel();
  }

  function enterWorkspace(target: Workspace, entry: WorkspaceEntry) {
    ++workspaceEntryRevision.current;
    const changed = target.path !== workspaceRef.current;
    if (changed) {
      gateSync.invalidate();
      setAttentionOpen(false);
      setRuntimeActivity({ tools: [], artifacts: [], agents: [], tasks: [], gates: [], attention_count: 0 });
    }
    draftProjectMember.current = entry.project ?? null;
    if (changed || entry.fresh) switchDesktopDraft(target.path, entry.session?.id ?? "");
    if (entry.fresh) {
      setLoadingSessionId("");
      saveDesktopSelection(target.path, null);
    }
    if (isDesktop) setError("");
    workspaceRef.current = target.path;
    setRecentProjects((current) => {
      const next = { ...current, [target.path]: Object.values(current).reduce((latest, value) => Math.max(latest, value + 1), Date.now()) };
      localStorage.setItem("willdeep-recent-projects", JSON.stringify(next));
      return next;
    });
    workspaceDefaultRef.current = target.access;
    // 引导选择写入工作区默认；这里只恢复入口携带的会话覆盖值。
    workspaceDraftApprovalRef.current = target.access === "read_only" ? null : entry.approvalMode ?? null;
    pendingWorkspaceSession.current = entry.session ? { ...entry.session, workspace: target.path } : null;
    skipWorkspaceRestore.current = entry.fresh ?? false;
    if (entry.fresh) localStorage.removeItem(`${lastSessionPrefix}${target.path}`);
    setWorkspace(target.path);
    if (!changed && entry.session) {
      pendingWorkspaceSession.current = null;
      void loadSessionRef.current(entry.session.id, entry.session.turnId);
    } else if (!changed && entry.fresh) {
      sessionIdRef.current = "";
      setSessionId(""); setChat([]); setApprovalMode(workspaceDraftApprovalRef.current); setWorkspacePolicy(target.access);
      setGoal(""); setGoalEnabled(false); pendingGoalPreference.current = null;
      setPermissionsOpen(false); setSessionModel(null); setSessionModelProviderId(null); setSessionReasoningLevel(null);
      setDraftModel(null); setModelOpen(false); setShareOpen(false);
    }
    if (isDesktop && entry.fresh) requestAnimationFrame(() => promptRef.current?.focus());
  }

  function switchDesktopDraft(path: string, id: string) {
    const key = desktopDraftId(path, id);
    const previous = desktopDraftKey.current;
    if (previous === key) return;
    desktopDraftKey.current = key;
    composerScopeRevision.current++;
    const batch = fileBatchRef.current;
    fileBatchRef.current = null;
    batch?.abort();
    setReadingFiles(false);
    setFileUploadError("");
    if (!isDesktop) {
      // Preserve the existing Web text draft, but never carry an old workspace's references across.
      setComposerDraft((draft) => draft.references.length ? { text: draft.text, references: [] } : draft);
      return;
    }
    if (previous) desktopDrafts.current.set(previous, { composer: composerDraftRef.current, attachments: attachmentsRef.current });
    const draft = desktopDrafts.current.get(key);
    setComposerDraft(draft?.composer ?? EMPTY_COMPOSER_DRAFT);
    setAttachments(draft?.attachments ?? []);
  }

  async function loadSession(id: string, activeTurnId: string | null = null) {
    if (busy) return;
    workspaceApproval.cancel();
    const revision = ++workspaceEntryRevision.current;
    setLoadingSessionId(id);
    try {
      const detail = await json<SessionDetail>(`/api/sessions/${encodeURIComponent(id)}`);
      if (revision !== workspaceEntryRevision.current) return;
      const target = workspaces.find((item) => item.path === detail.workspace);
      if (target && (detail.workspace !== workspaceRef.current || needsWorkspaceApproval(target))) {
        setLoadingSessionId("");
        requestWorkspaceEntry(target, { session: { id: detail.id, turnId: activeTurnId } });
        return;
      }
      if (detail.workspace !== workspaceRef.current) return;
      workspaceApproval.cancel();
      inputSuggestion.clear(); setError(""); setRuntimeFailure(null);
      applySessionDetail(detail);
      setLoadingSessionId("");
      if (activeTurnId) await resumeTurn(detail.id, activeTurnId);
    } catch (reason) {
      if (revision === workspaceEntryRevision.current) setError(`${t.loadFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
    } finally {
      if (revision === workspaceEntryRevision.current) setLoadingSessionId("");
    }
  }
  loadSessionRef.current = loadSession;

  function openRelatedSession(id: string, activeTurnId?: string | null) {
    setMobileSessionsOpen(false);
    if (id === sessionIdRef.current) return;
    if (isDesktop) {
      navigateInDesktop(() => void loadSessionRef.current(id, activeTurnId ?? sessions.find((item) => item.id === id)?.active_turn_id));
      return;
    }
    if (busy || hasComposerDraft) {
      // The current stream remains attached here; the independent conversation
      // opens with its own stream and approval controls.
      const url = new URL(window.location.href);
      url.searchParams.delete("workspace");
      url.searchParams.delete("fresh");
      url.searchParams.set("session", id);
      url.hash = "";
      window.open(url.toString(), "_blank", "noopener");
      return;
    }
    void loadSession(id, activeTurnId ?? sessions.find((item) => item.id === id)?.active_turn_id);
  }

  function openAttentionSession(id: string, activeTurnId: string | null, workspacePath?: string | null) {
    setAttentionOpen(false);
    setRail({ kind: "conversation" });
    const target = workspacePath?.trim() || null;
    if (target && target !== workspaceRef.current) {
      const entry = workspaces.find((item) => item.path === target);
      if (entry) {
        requestWorkspaceEntry(entry, { session: { id, turnId: activeTurnId } });
        return;
      }
    }
    if (id === sessionIdRef.current) {
      void refreshRuntimeActivity().then(() => requestAnimationFrame(() => {
        document.querySelector<HTMLElement>(".human-gate")?.scrollIntoView({ block: "center" });
      }));
    } else {
      openRelatedSession(id, activeTurnId);
    }
  }

  async function refreshSessions(focus?: NonNullable<typeof pinFocus.current>) {
    const next = await json<Session[]>("/api/sessions");
    if (focus) pinFocus.current = focus;
    setSessions(next);
  }

  function childRelationshipChanged(link: ChildLink) {
    // Relationship changes refresh navigation without reloading chat or clearing drafts.
    void workflowClient.invalidateQueries({ queryKey: childProposalsKey(link.child_session_id) });
    if (link.control_state === "detached") {
      setSessions((current) => current.map((item) => item.id === link.child_session_id ? { ...item, delegation_detached: true } : item));
      setSessionRelation((current) => current?.id === link.child_session_id ? { ...current, detached: true } : current);
    }
    void refreshSessions().catch((reason: unknown) => setError(`${t.loadFailed}: ${reason instanceof Error ? reason.message : String(reason)}`));
  }

  /// 面板摊开时再读一次档位：TUI 那边也能切，页面上的旧值会骗人。
  async function refreshApprovalMode(id: string) {
    const requestedWorkspace = workspaceRef.current;
    try {
      const detail = await json<SessionDetail>(`/api/sessions/${encodeURIComponent(id)}`);
      if (id !== sessionIdRef.current || requestedWorkspace !== workspaceRef.current) return;
      setApprovalMode(detail.approval_mode ?? null);
      setWorkspacePolicy(detail.workspace_access);
    } catch { /* 读不到就保留现值；真正的切换失败会在面板里报出来 */ }
  }

  function refreshTurnAttention() {
    if (workspace !== workspaceRef.current) return;
    // A completed stream can still leave other blockers in this session.
    // Re-read the host's reasons rather than dismissing the entire session.
    gateSync.invalidate();
    void refreshRuntimeActivity().catch(() => undefined);
    notifyGates();
  }

  async function refreshRuntimeActivity() {
    if (!workspace || workspace !== workspaceRef.current) return;
    const requested = sessionIdRef.current;
    const ticket = gateSync.request();
    const runtime = await loadRuntimeActivity(workspace, requested);
    if (requested !== sessionIdRef.current || workspace !== workspaceRef.current) return;
    const current = gateSync.snapshot(ticket, runtime);
    if (current) setRuntimeActivity(current);
    return current;
  }

  async function submitRuntimeGate(id: string, endpoint: string, value: object) {
    try {
      await mutate("/api/runtime/" + endpoint, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ workspace, session: sessionId || null, ...value }) });
    } catch (reason) {
      // The acknowledgement may have been lost, or a different device won.
      // Reconcile against the server before offering another submission.
      const current = await refreshRuntimeActivity().catch(() => undefined);
      if (current && !current.gates.some(gate => gate.id === id)) return;
      if (sessionId === sessionIdRef.current && workspace === workspaceRef.current) setError(t.runtimeActionFailed + " " + (reason instanceof Error ? reason.message : String(reason)));
      throw reason;
    }
    gateSync.close(id);
    setRuntimeActivity(current => gateSync.visible(current));
    notifyGates();
    void refreshRuntimeActivity().catch(() => undefined);
  }

  async function resolveRuntimeApproval(id: string, decision: "allow_once" | "allow_task" | "deny" | "always_allow") {
    return submitRuntimeGate(id, "approvals/" + encodeURIComponent(id) + "/resolve", { decision });
  }

  async function answerRuntimeQuestion(id: string, answer: string | null) {
    return submitRuntimeGate(id, "questions/" + encodeURIComponent(id) + "/answer", { answer });
  }

  function openRuntimeGate(id: string) {
    const card = document.getElementById(`runtime-gate-${id}`);
    if (!card) return;
    followBottomRef.current = false;
    setMobileSessionsOpen(false);
    card.scrollIntoView({ block: "center" });
    card.focus({ preventScroll: true });
  }

  const [sessionActionError, setSessionActionError] = useState("");
  async function moveSessionToProject(target: string) {
    if (!moveTarget || !workspaces.some((project) => project.path === target)) return;
    try {
      await mutate(`/api/sessions/${encodeURIComponent(moveTarget.id)}/project-group`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ workspace: target }) });
      const id = moveTarget.id;
      setSessions((current) => current.map((item) => item.id === id ? { ...item, project_workspace: target === item.workspace ? undefined : target } : item));
      const targetProjectId = projectsByPath.get(target)?.id;
      if (targetProjectId) setExpandedProjects((current) => new Set([...current, targetProjectId]));
      setMoveTarget(null);
    } catch (reason) { setMoveFailure(`${t.sessionActionFailed}: ${reason instanceof Error ? reason.message : String(reason)}`); }
  }
  const [deleteTarget, setDeleteTarget] = useState<Session | null>(null);
  const [deletePending, setDeletePending] = useState(false);
  const [forkTarget, setForkTarget] = useState<Session | null>(null);
  const [forkTitle, setForkTitle] = useState("");
  const [forkWorkspace, setForkWorkspace] = useState("");
  const [forkPending, setForkPending] = useState(false);
  const [forkFailure, setForkFailure] = useState("");
  const forkTitleInput = useRef<HTMLInputElement>(null);
  // 「回到第 N 步」：步骤列表由服务端算（只有 Runtime 跑完的轮次才能回），
  // 前端只问两件事——回到哪一步、文件跟不跟着回。
  const [rewindTarget, setRewindTarget] = useState<Session | null>(null);
  const [rewindPoints, setRewindPoints] = useState<RewindPoint[] | null>(null);
  const { toast, show: showToast, dismiss: dismissToast } = useAppToast();
  const [rewindLoading, setRewindLoading] = useState(false);
  const [rewindSelection, setRewindSelection] = useState<number>(-1);
  const [rewindFiles, setRewindFiles] = useState(true);
  const [rewindNotice, setRewindNotice] = useState("");

  function pickProjectFolder() {
    return new Promise<string | null>((resolve) => {
      folderPickerReply.current = resolve;
      pickDesktopWorkspace();
    });
  }

  function startProjectSession(project: RuntimeProject) {
    if (project.folders.length > 1) setChooserTarget(project);
    else if (project.folders[0]) startProjectSessionInFolder(project, project.folders[0]);
  }

  function startProjectSessionInFolder(project: RuntimeProject, folder: Workspace) {
    setChooserTarget(null);
    const current = workspaces.find((item) => item.id === folder.id) ?? folder;
    const member = Array.isArray(projectQuery.data?.projects) && projectQuery.data.supported !== false
      ? { project_id: project.id, workspace_id: folder.id } : undefined;
    const enter = () => requestWorkspaceEntry(current, { fresh: true, project: member });
    if (isDesktop) navigateInDesktop(enter);
    else enter();
  }

  function beginNewSession() {
    if (busy && !isDesktop) return;
    setRail({ kind: "conversation" });
    setMobileSessionsOpen(false);
      const visible = projects.flatMap((project) => project.folders);
    const current = visible.find((item) => item.path === workspaceRef.current)
      ?? visible.find((item) => item.active)
      ?? visible[0];
    const project = current && projectsByPath.get(current.path);
    if (project) startProjectSessionInFolder(project, current);
  }

  function openNewProject(initialPath?: string) {
    if (!projectsWritable) return;
    setEditorTarget({ project: { id: createRequestId(), name: "", revision: 0, folders: [] }, creating: true, initialPath });
  }

  async function prepareEditorFolder(path: string) {
    const { candidate } = await prepareProjectFolder(path);
    return candidate;
  }

  async function persistProjectEditor(request: import("./projectApi").ProjectSave) {
    if (!editorTarget) return;
    const id = editorTarget.project.id;
    const { project: saved } = await apiSaveProject(id, request);
    await Promise.all([projectQuery.refetch(), workspaceApproval.query.refetch()]);
    if (editorTarget.creating && saved) {
      if (saved.folders.length > 1) setChooserTarget(saved);
      else if (saved.folders[0]) {
        const first = saved.folders[0];
        const enter = () => requestWorkspaceEntry(first, { fresh: true, project: { project_id: saved.id, workspace_id: first.id } });
        if (isDesktop) navigateInDesktop(enter);
        else enter();
      }
    }
  }

  function beginAddProject() {
    // 新建项目统一走项目编辑器（含信任流程），不再有旧的即时登记路径。
    openNewProject();
  }

  // ⌘K 始终打开会话搜索。有插件命令时再在搜索弹窗里给一处入口去命令面板，
  // 不再让同一个快捷键在两种弹窗之间摇摆。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const modifier = event.metaKey || event.ctrlKey;
      if (modifier && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setShowPalette(false);
        setSearchOpen((current) => !current);
      } else if (modifier && event.key.toLowerCase() === "n" && !event.shiftKey && !event.altKey) {
        // 浏览器拦不住 Ctrl+N，但 Web 上按钮与 ⌘N 走同一条路；桌面壳的菜单也走这里。
        event.preventDefault();
        desktopActionHandlers.current.beginNewSession();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [workspaces]);

  function openSearchedSession(item: Session) {
    setSearchOpen(false);
    setSessionSearch("");
    setMobileSessionsOpen(false);
    const project = workspaces.find((candidate) => candidate.path === item.workspace);
    if (project && project.path !== workspaceRef.current) {
      requestWorkspaceEntry(project, { session: { id: item.id, turnId: item.active_turn_id } });
      return;
    }
    if (isDesktop && busy) openRelatedSession(item.id, item.active_turn_id);
    else void loadSession(item.id, item.active_turn_id);
  }

  const desktopActionHandlers = useRef({ openNewProject, beginNewSession });
  desktopActionHandlers.current = { openNewProject, beginNewSession };
  useEffect(() => {
    if (!isDesktop) return;
    const openFolder = (event: Event) => {
      if (!(event instanceof CustomEvent)) return;
      const path = typeof event.detail === "string" ? event.detail : null;
      const reply = folderPickerReply.current;
      folderPickerReply.current = null;
      if (reply) reply(path);
      else if (path) desktopActionHandlers.current.openNewProject(path);
    };
    const newSession = () => desktopActionHandlers.current.beginNewSession();
    const toggleChanges = () => setSidePanel((open) => open === "changes" ? null : "changes");
    window.addEventListener("willdeep-desktop-workspace", openFolder);
    window.addEventListener("willdeep-desktop-new-session", newSession);
    window.addEventListener("willdeep-desktop-toggle-changes", toggleChanges);
    return () => {
      window.removeEventListener("willdeep-desktop-workspace", openFolder);
      window.removeEventListener("willdeep-desktop-new-session", newSession);
      window.removeEventListener("willdeep-desktop-toggle-changes", toggleChanges);
    };
  }, [workspaces]);

  function sessionRow(item: Session, depth: number) {
    const selected = sessionId === item.id;
    return <Flex key={item.id} data-sidebar-session-id={item.id} className={`session-row${depth ? " nested" : ""}${depth === 2 ? " grandchild" : ""}${selected ? " selected" : ""}`} opacity={item.archived ? 0.68 : 1}
      onContextMenu={(event) => {
        // 没有插件贡献这个位置时不劫持右键——浏览器自带的菜单仍然该能用。
        if (!sessionContextEntries.length) return;
        event.preventDefault();
        setPopup({ entries: sessionContextEntries, x: event.clientX, y: event.clientY, args: { session: item.id } });
      }}>
      <button type="button" className="session-title" disabled={busy && !isDesktop} onClick={() => {
        if (isDesktop && busy) openRelatedSession(item.id, item.active_turn_id);
        else void loadSession(item.id, item.active_turn_id);
      }}>
        {item.parent_session_id && !item.delegation_detached && <span className="session-lineage-icon" title={childSessionsText(language).title}><GitFork size={12} aria-hidden="true" /></span>}
        {item.active && <span className="session-active-dot" aria-hidden="true" />}
        {/* 标题没生成时后端会带回首条用户消息。显示它而不是一排
            一模一样的 New session——那些会话是有内容的。 */}
        <span className={`session-row-label${item.preview ? " session-untitled" : ""}`}>{item.preview || item.title}</span>
        {item.pinned_at != null && <span className="session-pin" title={t.pinned} aria-label={t.pinned}><Pin size={13} aria-hidden="true" /></span>}
      </button>
      <SessionActionMenu
        title={item.preview || item.title}
        messages={t}
        pinned={item.pinned_at != null}
        archived={item.archived}
        busy={busy || deletePending}
        active={item.active || activeRuntimeSessionId === item.id}
        forkDisabled={cannotForkSession(item)}
        onAction={(action) => {
          setSessionActionError("");
          switch (action) {
            case "pin": void togglePinSession(item); break;
            case "rename": void renameSession(item); break;
            case "fork": openForkDialog(item); break;
            case "rewind": void openRewindDialog(item); break;
            case "export": void exportSession(item); break;
            case "move": setMoveFailure(""); setMoveTarget(item); break;
            case "archive": void toggleArchiveSession(item); break;
            case "delete": setDeleteTarget(item); break;
          }
        }}
      />
    </Flex>;
  }

  async function renameInstance() {
    if (!identity) return;
    const name = window.prompt(t.instanceRenamePrompt, identity.name)?.trim();
    if (!name || name === identity.name) return;
    try {
      const next = await renameIdentity(name);
      setIdentity(next);
      setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: t.instanceRenamed.replace("{name}", next.name) }]);
    } catch (reason) {
      setError(`${t.requestFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
    }
  }

  function reportSessionActionError(reason: unknown) {
    setSessionActionError(`${t.sessionActionFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
  }

  async function renameSession(target: Session) {
    const title = window.prompt(t.renamePrompt, target.title)?.trim();
    if (!title || title === target.title) return;
    try { await mutate(`/api/sessions/${encodeURIComponent(target.id)}/rename`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ title }) }); await refreshSessions(); }
    catch (reason) { reportSessionActionError(reason); }
  }

  async function togglePinSession(target: Session) {
    const action = target.pinned_at != null ? "unpin" : "pin";
    const previous = document.activeElement;
    try {
      await mutate(`/api/sessions/${encodeURIComponent(target.id)}/${action}`, { method: "POST" });
      if (action === "pin") setShowPinned(true);
      await refreshSessions({ id: target.id, previous });
    }
    catch (reason) { reportSessionActionError(reason); }
  }

  function sessionIsRunning(target: Session | null) {
    return target !== null && (activeRuntimeSessionId === target.id || (sessions.find((item) => item.id === target.id)?.active ?? target.active));
  }

  function cannotForkSession(target: Session) {
    const current = sessions.find((item) => item.id === target.id) ?? target;
    return busy || forkPending || activeRuntimeSessionId === current.id || current.active
      || current.parent_session_id != null || current.delegation_read_only === true;
  }

  function openForkDialog(target: Session) {
    if (cannotForkSession(target)) return;
    setForkTitle("");
    setForkWorkspace(target.workspace);
    setForkFailure("");
    setForkTarget(target);
  }

  async function confirmFork() {
    if (!forkTarget || cannotForkSession(forkTarget)) return;
    setForkPending(true);
    setForkFailure("");
    const title = forkTitle.trim() || undefined;
    const targetWorkspace = forkWorkspace && forkWorkspace !== forkTarget.workspace ? forkWorkspace : undefined;
    try {
      let fork: { id: string };
      try {
        fork = await json<{ id: string }>(`/api/sessions/${encodeURIComponent(forkTarget.id)}/fork`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ title, ...(targetWorkspace ? { workspace: targetWorkspace } : {}) }),
        });
      } catch (reason) {
        setForkFailure(`${t.sessionActionFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
        return;
      }
      setForkTarget(null);
      if (targetWorkspace) {
        const groupId = projectGroup(targetWorkspace);
        if (groupId) setExpandedProjects((current) => new Set(current).add(groupId));
      }
      try {
        await refreshSessions();
      } catch (reason) {
        setError(`${t.sessionActionFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
      }
      setMobileSessionsOpen(false);
      await loadSession(fork.id);
    } finally {
      setForkPending(false);
    }
  }

  async function openRewindDialog(target: Session) {
    setRewindTarget(target);
    setRewindNotice(""); setRewindLoading(true); setRewindPoints([]); setRewindSelection(-1); setRewindFiles(true);
    try {
      const points = await json<RewindPoint[]>(`/api/sessions/${encodeURIComponent(target.id)}/rewind-points`);
      setRewindPoints(points);
      // 默认停在最近的一步：最常见的回退是「上一步做错了」。
      setRewindSelection(points.length - 1);
      setRewindFiles(points.length > 0 && points[points.length - 1].can_restore_workspace);
    } catch (reason) { setRewindTarget(null); setRewindPoints(null); setError(`${t.sessionActionFailed}: ${reason instanceof Error ? reason.message : String(reason)}`); }
    finally { setRewindLoading(false); }
  }

  async function confirmRewind() {
    const target = rewindTarget; const points = rewindPoints; const point = points?.[rewindSelection];
    if (!target || !point) return;
    const restore_workspace = rewindFiles && point.can_restore_workspace;
    try {
      const result = await json<RewindResult>(`/api/sessions/${encodeURIComponent(target.id)}/rewind`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ through_turn_id: point.turn_id, restore_workspace }) });
      setRewindTarget(null);
      setRewindPoints(null);
      const done = (point.step === 0 ? t.rewindDoneBeginning : t.rewindDone.replace("{step}", String(point.step))).replace("{dropped}", String(result.dropped_turn_ids.length));
      const files = result.workspace ? ` · ${t.rewindFilesSummary.replace("{restored}", String(result.workspace.restored.length)).replace("{removed}", String(result.workspace.removed.length))}` : "";
      setRewindNotice(`${done}${files}`);
      await refreshSessions(); await loadSession(target.id);
    } catch (reason) { setError(`${t.sessionActionFailed}: ${reason instanceof Error ? reason.message : String(reason)}`); }
  }

  async function toggleArchiveSession(target: Session) {
    const action = target.archived ? "unarchive" : "archive";
    try { await mutate(`/api/sessions/${encodeURIComponent(target.id)}/${action}`, { method: "POST" }); await refreshSessions(); }
    catch (reason) { reportSessionActionError(reason); }
  }

  async function confirmDeleteSession() {
    const target = deleteTarget;
    if (!target || deletePending || busy || sessionIsRunning(target)) return;
    setDeletePending(true);
    try {
      await mutate(`/api/sessions/${encodeURIComponent(target.id)}`, { method: "DELETE", headers: { "content-type": "application/json" }, body: JSON.stringify({ confirmation: target.id }) });
      if (sessionIdRef.current === target.id) { setSessionId(""); setChat([]); setGoal(""); setGoalEnabled(false); pendingGoalPreference.current = null; setRuntimeFailure(null); }
      await refreshSessions();
    } catch (reason) { reportSessionActionError(reason); }
    finally { setDeleteTarget(null); setDeletePending(false); }
  }

  async function exportSession(target: Session) {
    try {
      const value = await json<unknown>(`/api/sessions/${encodeURIComponent(target.id)}/export`);
      const url = URL.createObjectURL(new Blob([JSON.stringify(value, null, 2)], { type: "application/json" }));
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `willdeep-session-${target.id}.json`;
      anchor.click();
      URL.revokeObjectURL(url);
      showToast("success", t.exportSessionSuccess.replace("{title}", target.preview || target.title));
    } catch (reason) {
      const detail = reason instanceof Error ? reason.message : String(reason);
      showToast("error", t.exportSessionFailed.replace("{reason}", detail));
    }
  }

  async function attachSelectedFiles(event: React.ChangeEvent<HTMLInputElement>) {
    const { files } = event.currentTarget;
    const selected = Array.from(files ?? []);
    // Clear the picker so the same file can be selected again after removal.
    event.currentTarget.value = "";
    if (!selected.length || fileBatchRef.current) return;
    const batch = new AbortController();
    fileBatchRef.current = batch;
    setReadingFiles(true);
    setFileUploadError("");
    const failures: string[] = [];
    try {
      for (const file of selected.slice(0, MAX_ATTACHMENTS)) {
        if (batch.signal.aborted) return;
        if (attachmentsRef.current.length >= MAX_ATTACHMENTS) {
          failures.push(attachmentText("limit", language));
          break;
        }
        try {
          const attachment = await readComposerFile(file, batch.signal);
          if (batch.signal.aborted) return;
          appendAttachment(attachment, (message) => failures.push(`${file.name}: ${message}`));
        } catch (reason) {
          if (batch.signal.aborted) return;
          const key = reason instanceof ComposerFileError ? reason.messageKey : "fileReadFailed";
          failures.push(`${file.name}: ${attachmentText(key, language)}`);
        }
      }
      if (selected.length > MAX_ATTACHMENTS && failures.length === 0) failures.push(attachmentText("limit", language));
      if (!batch.signal.aborted && failures.length) setFileUploadError(failures.join("\n"));
    } finally {
      if (fileBatchRef.current === batch) {
        fileBatchRef.current = null;
        setReadingFiles(false);
      }
    }
  }

  function attachImage(file: File) {
    if (file.size > MAX_IMAGE_BASE64 * 3 / 4) { setError(attachmentText("imageTooLarge", language)); return; }
    const reader = new FileReader(); reader.onerror = () => setError(attachmentText("imageFailed", language)); reader.onload = () => {
      const url = String(reader.result); const image = new Image(); image.onload = () => {
        const data = url.slice(url.indexOf(",") + 1);
        appendAttachment({ kind: "image", name: file.name || `${t.pastedImage}.png`, media_type: file.type, data, width: image.naturalWidth, height: image.naturalHeight });
      }; image.onerror = () => setError(attachmentText("imageFailed", language)); image.src = url;
    }; reader.readAsDataURL(file);
  }

  function handlePaste(event: React.ClipboardEvent<HTMLTextAreaElement>) {
    const imageFile = clipboardImageFile(event.clipboardData);
    if (imageFile) { event.preventDefault(); attachImage(imageFile); return; }
    const text = event.clipboardData.getData("text/plain");
    if (shouldAttachPastedText(text)) { event.preventDefault(); appendAttachment({ kind: "text", name: `${t.pastedText}-${attachmentsRef.current.length + 1}.txt`, content: text }); }
  }

  // `override` 给插件的 `window.willdeep.chat.send` 用：它递进来的文本要
  // 立刻起一个回合，而 setPrompt 是异步的——读 state 会读到上一轮的值。
  // 走的是与用户敲回车完全相同的这条路：审批档位与沙箱一个都不绕。
  async function send(override?: string, source: "composer" | "plugin" = "composer") {
    if (showSetup) { setSetupLater(false); return; }
    const fromComposer = source === "composer";
    if ((fromComposer && fileBatchRef.current) || workspaceApproval.pending || !workspaceRef.current) return;
    const messageText = override === undefined ? serializeComposerDraft(composerDraft) : override.trim();
    const typed = composerCommandText(messageText);
    const clearCommandText = () => { if (fromComposer) setPrompt(""); };
    if (selectedSession?.archived) { setError(`${t.requestFailed}: ${t.archived}`); return; }
    if (typed === "/clear") { setChat([]); clearCommandText(); return; }
    if (typed === "/help") { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: t.helpText }]); clearCommandText(); return; }
    if (typed === "/skills") { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: composer.skills.length ? composer.skills.map((skill) => `$${skill.identifier} · ${skill.name}\n${skill.description}`).join("\n\n") : t.noSkills }]); clearCommandText(); return; }
    if (typed === "/goal off") { updateGoalPreference(goal, false); setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: t.goalOff }]); clearCommandText(); return; }
    if (typed === "/goal") { if (goal.trim()) updateGoalPreference(goal, true); setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: goal.trim() ? `${t.goalSet}: ${goal.trim()}` : t.goalNeedsText }]); clearCommandText(); return; }
    if (typed === "/short" || typed === "/verbose") {
      clearCommandText();
      // 风格记在会话上。还没有会话时无处可记，先说清楚，不假装已经切过去了。
      if (!sessionId) { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: t.shortNeedsSession }]); return; }
      const detailed = typed === "/verbose";
      try {
        await mutate(`/api/sessions/${encodeURIComponent(sessionId)}/response-style`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ response_style: detailed ? "detailed" : "short" }) });
        replyStyleRef.current = detailed ? "detailed" : "short";
        setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: detailed ? t.verboseOn : t.shortOn }]);
      } catch (reason) { setError(`${t.requestFailed}: ${reason instanceof Error ? reason.message : String(reason)}`); }
      return;
    }
    if (typed === "/name" || typed.startsWith("/name ")) {
      clearCommandText();
      // 改名是本机管理动作：插件页面不能替用户改这台机器的身份。
      if (source === "plugin") { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: t.instancePluginBlocked }]); return; }
      const argument = typed.slice("/name".length).trim();
      if (!argument) {
        setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: identity ? `${t.instanceName}: ${identity.name} · ${identity.id}\n${t.instanceUsage}` : `${t.instanceUnavailable}\n${t.instanceUsage}` }]);
        return;
      }
      try {
        const next = await renameIdentity(argument);
        setIdentity(next);
        setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: t.instanceRenamed.replace("{name}", next.name) }]);
      } catch (reason) { setError(`${t.requestFailed}: ${reason instanceof Error ? reason.message : String(reason)}`); }
      return;
    }
    // 审批档位是本机管理动作：面板是主入口，这条命令只是同一条路的口令版。
    if (typed === "/permissions" || typed.startsWith("/permissions ")) {
      clearCommandText();
      const copy = permissionsText(language);
      // 插件页面也能调 send()。档位只认用户亲手敲的字——否则一个页面就能
      // 替用户把会话升到完全访问。
      if (source === "plugin") { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.pluginBlocked }]); return; }
      if (!sessionId) { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.needsSession }]); return; }
      const argument = typed.slice("/permissions".length).trim();
      if (!argument) { setPermissionsOpen(true); void refreshApprovalMode(sessionId); return; }
      const [word, ...flags] = argument.toLowerCase().split(/\s+/);
      const mode = (["strict", "smart", "workspace_write", "full_access"] as WorkspaceAccess[])
        .find((item) => item === word || item.replace(/_/g, "-") === word);
      if (!mode) { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.usage }]); return; }
      if (workspacePolicy === "read_only") { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.readOnlyWorkspace }]); return; }
      // 完全访问多一道确认，且确认必须是用户亲手敲的那个词。
      if (mode === "full_access" && !flags.includes("confirm")) { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.fullConfirmHint }]); return; }
      try {
        await changeApprovalMode(sessionId, mode);
        setApprovalMode(mode);
        setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.saved.replace("{mode}", accessLabel(mode, t)) }]);
      } catch (reason) { setError(`${copy.failed}: ${reason instanceof Error ? reason.message : String(reason)}`); }
      return;
    }
    // 换模型同样是本机管理动作：面板是主入口，这条命令是同一件事的口令版。
    if (typed === "/model" || typed.startsWith("/model ")) {
      clearCommandText();
      const copy = modelText(language);
      if (source === "plugin") { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.pluginBlocked }]); return; }
      if (!sessionId) { setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.noSession }]); return; }
      const argument = typed.slice("/model".length).trim();
      if (!argument) { setModelOpen(true); return; }
      try {
        await changeModel(sessionId, argument);
        setSessionModel(argument);
        setSessionModelProviderId(null);
        setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.applied.replace("{model}", argument) }]);
      } catch (reason) {
        if (reason instanceof ModelSwitchFailure && reason.status === 403) setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: copy.notWritable }]);
        else setError(`${copy.failed}: ${reason instanceof Error ? reason.message : String(reason)}`);
      }
      return;
    }
    const goalToStart = typed.startsWith("/goal ") ? typed.slice(6).trim() : "";
    if (goalToStart) {
      updateGoalPreference(goalToStart, true);
      setChat((current) => [...current, { id: nextId("assistant"), role: "assistant", content: `${t.goalSet}: ${goalToStart}` }]);
      if (busy) { clearCommandText(); return; }
    }
    const outgoing = captureSubmission(source);
    const content = goalToStart || messageText || (outgoing.hasAttachments ? t.attachmentPrompt : ""); if (!content || !workspace) return;
    // 普通输入不是审批决定或工具提问的答案。恢复现有入口，并保留草稿。
    if (!typed.startsWith("/") && visibleHumanGates.length) {
      const feedback = runningInputFeedback(runtimeActivity, sessionId, language);
      setSubmissionNotice({ sessionId, text: `${feedback.text} · ${queueText("inputRetained", language)}` });
      if (feedback.gateId) openRuntimeGate(feedback.gateId);
      return;
    }
    // 采用过的建议在真正发出去这一刻结算：原样 / 改过 / 重写由服务端判定。
    if (fromComposer) inputSuggestion.settleSent(messageText);
    // 旧 steer 仅内存入箱且无幂等键；保留 Runtime 持久队列，不能把入队说成模型已读。
    if (busy || selectedSession?.active || activeRuntimeSessionId === sessionId && Boolean(sessionId)) { await enqueueDraft(content, source); return; }
    setSubmissionNotice(null);
    const activeGoal = goalToStart || (goalEnabled ? goal : "");
    const harnessPrompt = activeGoal && content !== "/compress" ? `<goal>\n${activeGoal}\n</goal>\nContinue until this goal is genuinely complete.\n\n${content}` : content;
    // 新会话第一条消息顺便把开局选好的模型与档位带上：会话是这条消息建的，
    // 不带上它们就只能等建好之后再补一次，中间那一轮已经按默认跑掉了。
    const draftChoices = sessionId ? {} : {
      ...(draftProjectMember.current ? { project: draftProjectMember.current } : {}),
      model: draftModel?.model ?? null,
      provider_id: draftModel?.providerId ?? null,
      approval_mode: approvalMode,
      // 升到完全访问要在请求里显式确认；面板上的勾选就是那次确认。
      approval_confirm: approvalMode ? isDangerousAccess(approvalMode) : false,
    };
    const payload = { prompt: harnessPrompt, session_id: sessionId || null, workspace, language, attachments: outgoing.attachments, ...draftChoices };
    const fingerprint = JSON.stringify(payload);
    const request = outgoing.request.current?.fingerprint === fingerprint ? outgoing.request.current : { fingerprint, id: createRequestId() };
    const requestBody = JSON.stringify({ ...payload, request_id: request.id });
    if (!chatBodyFits(requestBody)) { setError(attachmentText("batchTooLarge", language)); return; }
    outgoing.request.current = request;
    const runId = nextId("run"); const controller = new AbortController(); abortRef.current = controller;
    const startedAt = Date.now();
    activeRunRef.current = runId;
    followBottomRef.current = true;
    setLoadingSessionId("");
    setError(""); setRuntimeFailure(null); setActivity(t.thinking); setBusy(true);
    inputSuggestion.clear();
    const userMessageId = nextId("user");
    setChat((current) => [...current, {
      id: userMessageId, role: "user", metadata: { sent_at_ms: startedAt },
      content: `${content}${outgoing.hasAttachments ? `\n[${outgoing.attachments.length} ${t.attachmentCount}]` : ""}`,
    }, { id: runId, role: "activity", content: "", steps: [] }]);
    let terminalFailure = false;
    let terminalFailureMessage = "";
    try {
      const response = await fetch("/api/chat/stream", { method: "POST", signal: controller.signal, headers: { "content-type": "application/json", accept: "text/event-stream" }, body: requestBody });
      let answer = "";
      let completedSessionId = sessionId;
      let completedTurnId: string | null = null;
      let terminal = false;
      await readEventStream<RuntimeStreamEvent>(response, async (event) => {
        if (event.type === "submitted" && event.turn_id) {
          const sentAt = event.occurred_at_ms;
          if (sentAt !== undefined) setChat((current) => current.map((message) =>
            message.id === userMessageId ? { ...message, metadata: { sent_at_ms: sentAt } } : message));
          if (outgoing.request.current === request) outgoing.request.current = null;
          outgoing.accepted();
        }
        if (event.session_id) completedSessionId = event.session_id;
        if (event.turn_id) completedTurnId = event.turn_id;
        const result = await applyStreamEvent(event, runId);
        if (result.terminal && result.error) {
          terminalFailure = Boolean(event.turn_id);
          terminalFailureMessage = result.error;
          throw new Error(result.error);
        }
        if (result.terminal) {
          terminal = true;
          answer = result.text || t.emptyReply;
        }
        return terminal;
      });
      if (!terminal) throw new Error(t.streamDisconnected);
      updateRun(runId, (steps) => settleActiveSteps(steps, Date.now()));
      // 简洁模式的中途文字只摆在状态行上。收尾是它进聊天区的时候：正文与它相同就落这一段，
      // 正文在它前面拼了提示就两段都落。状态行随之撤掉。
      const held = conciseLineRef.current?.text ?? null;
      conciseLineRef.current = null;
      const head = unshownReply(answer, held);
      setChat((current) => {
        const settled = current.filter((message) => message.role !== "status");
        const bubbles: ChatMessage[] = [];
        if (head) bubbles.push({ id: nextId("assistant"), role: "assistant", content: head });
        if (held && usesShortStyle(replyStyleRef.current)) bubbles.push({ id: nextId("assistant"), role: "assistant", content: held });
        if (!bubbles.length) bubbles.push({ id: nextId("assistant"), role: "assistant", content: answer || t.emptyReply });
        return [...settled, ...bubbles];
      });
      const divider = turnDivider(runId, startedAt);
      if (completedSessionId) {
        const detail = await json<SessionDetail>(`/api/sessions/${encodeURIComponent(completedSessionId)}`);
        // Accept a model revision only after the turn that carried this goal.
        // A /goal entered while an older turn runs has not reached the model yet.
        if (activeGoal && content !== "/compress" && awaitingGoalSubmission.current.get(completedSessionId) === activeGoal) {
          awaitingGoalSubmission.current.delete(completedSessionId);
        }
        applySessionDetail(detail);
      }
      setChat((current) => [...current, divider]);
      requestInputSuggestion(completedSessionId, completedTurnId);
      refreshSessions().catch(() => undefined);
    } catch (reason) {
      const recoverSessionId = activeSessionRef.current;
      const recoverTurnId = activeTurnRef.current;
      if (controller.signal.aborted) {
        if (pendingDesktopNavigation.current) void refreshSessions().catch((error: unknown) => console.warn("Could not refresh sessions after detaching the stream", error));
      } else if (recoverSessionId && recoverTurnId && !terminalFailure) {
        if (abortRef.current === controller) abortRef.current = null;
        if (activeRunRef.current === runId) activeRunRef.current = null;
        setBusy(false);
        setActivity(t.reconnecting);
        await resumeTurn(recoverSessionId, recoverTurnId);
      } else {
        keepInterruptedLine();
        setError(terminalFailureMessage || `${t.requestFailed}: ${reason instanceof Error ? reason.message : String(reason)}`);
      }
    } finally { if (abortRef.current === controller) abortRef.current = null; if (activeRunRef.current === runId) activeRunRef.current = null; activeTurnRef.current = null; activeSessionRef.current = null; setActiveRuntimeSessionId(""); pendingStopRef.current = false; setBusy(false); setActivity(""); }
  }

  // 一级入口栏之后，右侧要么是对话（原有侧栏 + 聊天），要么是一个插件目的地
  // （它的配套侧栏 + 页面），要么是插件中心。入口、侧栏与中央页永远来自
  // 同一个 descriptor，不会出现入口属于 A、侧栏属于 B 的半切换状态。
  const railNav = <PluginRail entries={pluginEntries} selection={rail} messages={t} brandLabel={agentText("brand", language)} language={language} agentsLabel={agentText("title", language)} experimentsLabel={agentText("experimentTitle", language)} agentsGroupLabel={agentText("navigationGroup", language)} showCli={isDesktop} onSelect={navigateRail} />;
  if (showSetup && !setupLater) return <ConfigurationSettings compact messages={t} language={language} onDone={finishSetup} onLater={() => setSetupLater(true)} />;
  const setupGuide = <>
    <CredentialRequests language={language} />
    {(!setup.isPending || setupLater) && workspaceApproval.pending && <WorkspaceApprovalGuide key={workspaceApproval.pending.revision} path={workspaceApproval.pending.workspace.path} language={language} messages={t} onSave={workspaceApproval.apply} onCancel={cancelWorkspaceEntry} />}
    {showSetup ? <div className="setup-resume">{setupText(language).reminder}<button onClick={() => setSetupLater(false)}>{setupText(language).resume}</button></div> : setup.isError ? <Box role="alert" className="provider-setup">{t.setupCheckFailed}<Button onClick={() => void setup.refetch()}>{t.retry}</Button></Box> : null}
  </>;

  if (rail.kind === "configuration") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<Box as="main" flex="1" minW="0" overflow="hidden"><BuiltinConfigurationWorkspace messages={t} locale={language} colorScheme={colorScheme} onIdentityChange={setIdentity}
      currentProvider={sessionId ? sessionModelProviderId : draftModel?.providerId} currentModel={sessionId ? sessionModel : draftModel?.model} onBack={() => navigateRail({ kind: "conversation" })} /></Box>{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "agents" || rail.kind === "agent-experiments") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<AgentLibrary mode={rail.kind === "agents" ? "library" : "experiments"} onDirty={trackAgentDirty} onNavigate={mode => setRail({kind:mode === "library" ? "agents" : "agent-experiments"})} language={language} onTrial={(text) => { setPrompt(text); setRail({ kind: "conversation" }); }} />{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "schedules" || rail.kind === "automations") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<ScheduleManager page={rail.kind} onNavigate={(kind) => navigateRail({ kind })} onDirty={trackScheduleDirty} workspaces={workspaces} workspace={workspace} language={language} messages={t} onPickFolder={isDesktop ? pickProjectFolder : undefined} onOpenSession={(id, turnId) => {
      if (!navigateRail({ kind: "conversation" })) return;
      if (busy) { setError(scheduleText("sessionSwitchBusy", language)); return; }
      void loadSessionRef.current(id, turnId ?? null);
    }} />{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "federation") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<main className="intake-manager"><header><h1>{t.federationEntry}</h1></header><FederationPanel language={language} onOpenIntake={() => navigateRail({ kind: "intake" })} onOpenSession={(id) => { setRail({ kind: "conversation" }); void loadSessionRef.current(id); }} /></main>{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "intake") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<IntakeManager language={language} onOpenSession={(id) => { setRail({ kind: "conversation" }); void loadSessionRef.current(id); }} />{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "mcp") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<McpPage messages={t} />{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "cli") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<CliInstall messages={t} />{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "mcp-servers") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">{railNav}<McpServers messages={t} />{pluginOverlays}</Flex></Box>;
  }

  if (rail.kind === "center") {
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">
      {railNav}
      <PluginCenter
        plugins={pluginReviewQuery.data?.plugins ?? plugins}
        failures={pluginReviewQuery.data?.failures ?? pluginFailures}
        messages={t}
        language={language}
        installAvailable={(pluginReviewQuery.data ?? pluginsQuery.data)?.install_available === true}
        reviewAvailable={pluginReviewQuery.isSuccess && !pluginReviewQuery.isFetching}
        reviewFetching={pluginReviewQuery.isFetching}
        onChanged={async () => {
          refreshPluginViews();
          await pluginReviewQuery.refetch();
        }}
      />
      {pluginOverlays}
    </Flex></Box>;
  }

  if (rail.kind === "plugin" && activePlugin) {
    const { plugin, destination } = activePlugin;
    return <Box>{setupGuide}<Flex minH="100vh" bg="var(--bg-page)" color="var(--text)">
      {railNav}
      {destination.sidebar?.mode === "declarative" && <PluginSidebar key={"sidebar-" + pluginRevision(plugin)} plugin={plugin} destination={destination} locale={language} messages={t} reloadToken={pluginReloadToken} onNavigate={navigateToDestination} onSelectItem={setPluginSelectedItem} selectedItemId={pluginSelectedItem} onRowContextMenu={(event, componentId, commands) => {
        const entries = menuEntries(plugins, "plugin.sidebar.row.context").filter((entry) => entry.pluginId === plugin.id && (!commands.length || commands.includes(entry.commandId)));
        if (!entries.length) return;
        event.preventDefault();
        setPopup({ entries, x: event.clientX, y: event.clientY, args: { item: componentId } });
      }} />}
      <PluginPage key={pluginRevision(plugin)} plugin={plugin} destination={destination} messages={t} locale={language} colorScheme={colorScheme} workspace={workspace || null} sessionId={sessionId || null} selectedItemId={pluginSelectedItem} onSelectItem={setPluginSelectedItem} onNavigate={navigateToDestination} onOpenPluginCenter={() => setRail({ kind: "center" })} busy={busy} onChatText={(text, sendNow) => {
        setRail({ kind: "conversation" });
        if (sendNow) void send(text, "plugin"); else setPrompt(text);
      }} onOpenSession={(id) => { setRail({ kind: "conversation" }); void loadSessionRef.current(id); }} onOpenAttentionSession={openAttentionSession} />
      {pluginOverlays}
    </Flex></Box>;
  }

  return <Box>{setupGuide}<Flex className={isDesktop ? "chat-workspace desktop-workspace" : "chat-workspace"} minH="100vh" bg="var(--bg-page)" color="var(--text)">
    {railNav}
    {/* 侧栏本身不滚动：只有会话列表滚。这样列表能吃掉全部剩余高度，
        而不是被上面几块设置挤到下半屏。 */}
    {mobileSessionsOpen && <button className="session-sidebar-backdrop" aria-label={t.cancel} onClick={() => setMobileSessionsOpen(false)} />}
    <Box as="aside" id="chat-session-sidebar" ref={sessionSidebarRef} aria-label={t.session} className={`chat-sidebar${mobileSessionsOpen ? " mobile-open" : ""}${projectsHidden ? " desktop-projects-hidden" : ""}`} onKeyDown={(event) => {
      // Menu and dialog events bubble through the React portal, but Escape closes only that top layer.
      if (event.key === "Escape" && !event.defaultPrevented && event.target instanceof Node && event.currentTarget.contains(event.target)) setMobileSessionsOpen(false);
    }} onClick={(event) => { if (event.target instanceof Element && event.target.closest(".session-title")) setMobileSessionsOpen(false); }} w={{ base: "0", md: "var(--session-sidebar-width, 260px)" }} display={{ base: "none", md: "flex" }} flexDir="column" borderRight="1px solid" borderColor="var(--border-subtle)" p="5" bg="var(--bg-surface)" overflow="hidden">
      <Flex justify="space-between" align="flex-start" mb="4">
        <Box minW="0">
          <Flex align="center" gap="2">
            <Heading size="md" lineHeight="1.2">{t.appName}</Heading>
            {identity && <button type="button" className="instance-name" title={`${t.instanceRenameHint} · ${identity.id}`} onClick={() => void renameInstance()}>{identity.name}</button>}
          </Flex>
        </Box>
        {!isDesktop && <SidebarSettings messages={t} language={language} onLanguageChange={setLanguage} />}
      </Flex>
      <div className="session-primary-actions">
        <button type="button" className="session-primary-action session-primary-new" title={t.newSessionShortcut} disabled={busy && !isDesktop} onClick={beginNewSession}>
          <Plus size={18} aria-hidden="true" />{t.sidebarNewChat}
        </button>
        <button type="button" className="session-primary-action" title={t.searchShortcut} onClick={() => setSearchOpen(true)}>
          <Search size={17} aria-hidden="true" />{t.sidebarSearch}
        </button>
      </div>
      <div className="session-grouping-toolbar">
        <div className="session-grouping" role="group" aria-label={t.sessionGrouping}>
          <button type="button" title={t.groupByDate} aria-label={t.groupByDate} aria-pressed={sessionGrouping === "date"} onClick={() => changeSessionGrouping("date")}>
            <CalendarDays size={14} aria-hidden="true" />
          </button>
          <button type="button" title={t.groupByProject} aria-label={t.groupByProject} aria-pressed={sessionGrouping === "project"} onClick={() => changeSessionGrouping("project")}>
            <Folder size={14} aria-hidden="true" />
          </button>
        </div>
      </div>
      {/* 会话区吃掉剩余高度。minH=0 是必须的：没有它，flex 子项的最小高度是
          内容高度，列表撑破容器而不是内部滚动。 */}
      <Flex direction="column" flex="1" minH="0">
        {sessionActionError && <Text role="alert" className="session-action-error">{sessionActionError}</Text>}
        <Box className="session-list" flex="1" minH="0">
          {pinnedSessions.length > 0 && <Box className="pinned-sessions">
            <div className="project-head">
              <button type="button" className="project-toggle" aria-expanded={showPinned} onClick={() => setShowPinned((open) => !open)}>
                <span className={`archived-caret${showPinned ? " open" : ""}`} aria-hidden="true">▸</span>
                <Pin size={15} aria-hidden="true" /><span className="project-name">{t.pinnedSessions}</span>
              </button>
            </div>
            {showPinned && <VStack align="stretch" gap="0">{pinnedSessions.map((item) => sessionRow(item, 0))}</VStack>}
          </Box>}
          {sessionGrouping === "date" ? <>
          {!datedSessions.length && !pinnedSessions.length && <Text color="var(--text-faint)" fontSize="sm">{t.noDatedSessions}</Text>}
          {datedSessions.map(({ group, label, sessions: items }) => {
            const open = !collapsedDates.has(group);
            return <Box key={group} className="project-group session-date-group">
              <div className="project-head"><button type="button" className="project-toggle" aria-expanded={open} onClick={() => setCollapsedDates((current) => {
                const next = new Set(current);
                if (next.has(group)) next.delete(group); else next.add(group);
                return next;
              })}>
                <span className={`archived-caret${open ? " open" : ""}`} aria-hidden="true">▸</span>
                <span className="project-name session-date-label">{label}</span>
              </button></div>
              {open && <VStack align="stretch" gap="0" className="session-date-rows">
                {sessionTree(items).map((entry) => sessionRow(entry.session, entry.depth))}
              </VStack>}
            </Box>;
          })}</> : <>
          <div className="session-project-header">
            <h2>{t.projects}</h2>
            {projectsWritable && <button type="button" className="workspace-add" title={t.newProject} aria-label={t.newProject} onClick={beginAddProject}>
              <FolderPlus size={17} aria-hidden="true" />
            </button>}
          </div>
          {!orderedProjects.length && !projectSessions.get("")?.length && <Text color="var(--text-faint)" fontSize="sm">{t.noSessions}</Text>}
          {orderedProjects.map((project) => {
            const matched = projectSessions.get(project.id) ?? [];
            const pinnedCount = projectPinnedCounts.get(project.id) ?? 0;
            const open = expandedProjects.has(project.id);
            const shown = listedSessionCount(matched.length, projectShown[project.id] ?? PROJECT_PREVIEW, false);
            // A newly reassigned session must remain visible even below the normal row cap.
            const movedBeyondLimit = matched.slice(shown).filter((item) => item.project_workspace && projectGroup(item.project_workspace) === project.id && projectGroup(item.workspace) !== project.id);
            const rows = sessionTree([...matched.slice(0, shown), ...movedBeyondLimit]);
            const canShowMore = shown < Math.min(matched.length, PROJECT_CAP);
            const canCollapse = shown > PROJECT_PREVIEW;
            const capped = shown >= PROJECT_CAP && matched.length > PROJECT_CAP && movedBeyondLimit.length === 0;
            return <Box key={project.id} className="project-group">
              <div className={`project-head${projectGroup(workspace) === project.id ? " current" : ""}`}>
                <button type="button" className="project-toggle" aria-expanded={open} title={project.path} onClick={() => setExpandedProjects((current) => { const next = new Set(current); if (next.has(project.id)) next.delete(project.id); else next.add(project.id); return next; })}>
                  <span className={`archived-caret${open ? " open" : ""}`}>▸</span>
                  <FolderGit2 size={13} />
                  <span className="project-name">{project.name}</span>
                  <span className="project-count">{matched.length + pinnedCount}</span>
                </button>
                <button type="button" className="project-new" title={t.newSessionIn} aria-label={t.newSessionIn} disabled={busy && !isDesktop} onClick={() => startProjectSession(project)}><SfIcon name="sf:plus.circle" size={13} /></button>
                {projectsWritable && <button type="button" className="project-edit" title={t.editProject} aria-label={t.editProject} onClick={() => setEditorTarget({ project, creating: false })}><Ellipsis size={14} aria-hidden="true" /></button>}
              </div>
              {open && <VStack align="stretch" gap="1" className="project-sessions">
                {rows.map((entry) => sessionRow(entry.session, entry.depth))}
                {!rows.length && <Text color="var(--text-faint)" fontSize="sm" pl="5">{pinnedCount ? t.allSessionsPinned : t.noSessions}</Text>}
                {(canShowMore || canCollapse) && <div className="project-more">
                  {canShowMore && <button type="button" onClick={() => setProjectShown((current) => ({ ...current, [project.id]: afterShowMore(current[project.id] ?? PROJECT_PREVIEW) }))}>{t.showMoreSessions}</button>}
                  {canCollapse && <button type="button" onClick={() => setProjectShown((current) => ({ ...current, [project.id]: PROJECT_PREVIEW }))}>{t.collapseSessions}</button>}
                </div>}
                {capped && <Text color="var(--text-ghost)" fontSize="2xs" pl="5">{t.sessionLimit.replace("{count}", String(PROJECT_CAP))}</Text>}
              </VStack>}
            </Box>;
          })}
          {!!projectSessions.get("")?.length && <Box className="project-group">
            <div className="session-project-header"><h2>{t.unassignedSessions}</h2></div>
            {sessionTree(projectSessions.get("") ?? []).map((entry) => sessionRow(entry.session, entry.depth))}
          </Box>}
          </>}
        </Box>
        {/* 已归档会话固定在列表下方，不跟着滚动。会话多的项目会把滚动区顶得很长，
            收在滚动区底部就等于藏起来了——用户看不到这个入口。展开后的归档列表
            自己限高滚动，仍然不挤压项目树。 */}
        {archivedSessions.length > 0 && <Box className="archived-section" flex="0 0 auto">
          <button type="button" className="archived-toggle" aria-expanded={showArchived} onClick={() => setShowArchived((current) => !current)}>
            <span className={`archived-caret${showArchived ? " open" : ""}`}>▸</span>{t.showArchived} ({archivedSessions.length})
          </button>
          {showArchived && <VStack align="stretch" gap="1" className="archived-sessions">{sessionTree(archivedSessions).map((entry) => sessionRow(entry.session, entry.depth))}</VStack>}
        </Box>}
        {rewindNotice && <Text mt="1" fontSize="xs" color="var(--text-dim)">{rewindNotice}</Text>}
      </Flex>
      {isDesktop ? <div className="desktop-sidebar-footer"><div className="desktop-sidebar-settings"><SidebarSettings messages={t} language={language} onLanguageChange={setLanguage} /><DesktopMobilePairing language={language} /></div><DesktopVersions language={language} version={version} /></div> : <Text as="footer" mt="5" pt="3" borderTop="1px solid" borderColor="var(--bg-panel-hover)" color="var(--text-ghost)" fontSize="2xs" textAlign="right">{t.version}: {version ? `v${version}` : "—"}</Text>}
      {/* closeOnInteractOutside 必须显式写：zag 对 role="alertdialog" 默认关掉外部点击，
          于是这个框只认 Esc，点旁边的输入框什么也不发生。删除仍要点「删除」才发生，
          点外面等同取消，没有误删风险。 */}
      {editorTarget && <ProjectEditor
        project={editorTarget.project}
        creating={editorTarget.creating}
        key={editorTarget.project.id}
        language={language}
        initialPath={editorTarget.initialPath}
        pickFolder={isDesktop && !editorTarget.initialPath ? pickProjectFolder : undefined}
        prepare={prepareEditorFolder}
        save={persistProjectEditor}
        close={() => setEditorTarget(null)}
      />}
      <Dialog.Root open={moveTarget !== null} onOpenChange={({ open }) => { if (!open) setMoveTarget(null); }}>
        <Portal>
          <Dialog.Backdrop bg="var(--shadow)" />
          <Dialog.Positioner>
            <Dialog.Content bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="14px" maxW="480px" w="92vw">
              <Dialog.Header><Dialog.Title fontSize="md">{t.moveSessionTitle}</Dialog.Title></Dialog.Header>
              <Dialog.Body>
                <Text fontSize="sm" color="var(--text-dim)">{t.moveSessionHint}</Text>
                {moveFailure && <Text role="alert" color="var(--danger-text)">{moveFailure}</Text>}
                <div className="project-picker" role="listbox" aria-label={t.moveSessionTitle}>
                  {orderedProjects.map((project) => <button key={project.id} type="button" role="option" aria-selected={project.path === (moveTarget?.project_workspace ?? moveTarget?.workspace)} onClick={() => moveSessionToProject(project.path)}>
                    <FolderGit2 size={15} aria-hidden="true" /><span className="project-picker-name">{project.name}</span>
                    {project.path === moveTarget?.workspace && <span className="project-picker-path">{t.moveSessionCurrent}</span>}
                  </button>)}
                </div>
              </Dialog.Body>
            </Dialog.Content>
          </Dialog.Positioner>
        </Portal>
      </Dialog.Root>
      <Dialog.Root open={attentionOpen} onOpenChange={({ open }) => setAttentionOpen(open)}>
        <Portal>
          <Dialog.Backdrop bg="var(--shadow)" />
          <Dialog.Positioner>
            <Dialog.Content bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="14px" maxW="480px" w="92vw">
              <Dialog.Header><Dialog.Title fontSize="md">{attentionMessages[language].sessions}</Dialog.Title></Dialog.Header>
              <Dialog.Body>
                <div className="attention-session-list">
                  {(runtimeActivity.attention_sessions ?? []).map((item) => <button key={item.session_id} type="button" onClick={() => openAttentionSession(item.session_id, item.active_turn_id ?? null)}>
                    <span>{item.title?.trim() || attentionMessages[language].untitled.replace("{id}", item.session_id.slice(0, 8))}</span>
                    <small>{item.reasons.map((reason) => attentionMessages[language][reason.status]).join(" · ")}</small>
                  </button>)}
                  {!runtimeActivity.attention_sessions?.length && <p>{attentionMessages[language].empty}</p>}
                </div>
              </Dialog.Body>
            </Dialog.Content>
          </Dialog.Positioner>
        </Portal>
      </Dialog.Root>
      <Dialog.Root open={searchOpen} initialFocusEl={() => searchInput.current} onOpenChange={({ open }) => setSearchOpen(open)}>
        <Portal>
          <Dialog.Backdrop bg="var(--shadow)" />
          <Dialog.Positioner alignItems="flex-start" pt="12vh">
            <Dialog.Content className="session-search-dialog" bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="14px" maxW="640px" w="92vw">
              <Dialog.Header pb="2">
                <Dialog.Title fontSize="md">{t.searchDialogTitle}</Dialog.Title>
                <Dialog.Description fontSize="xs" color="var(--text-dim)">{t.searchDialogHint}</Dialog.Description>
              </Dialog.Header>
              <Dialog.Body>
                <div className="session-search"><Search size={15} /><Input ref={searchInput} size="sm" value={sessionSearch} placeholder={t.searchSessions} aria-label={t.searchSessions} color="var(--text)" _placeholder={{ color: "var(--text-ghost)" }} bg="var(--bg-page)" borderColor="var(--border)"
                  onChange={(event) => { setSessionSearch(event.target.value); setSearchSelection(0); }}
                  onKeyDown={(event) => {
                    const results = searchResults();
                    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                      event.preventDefault();
                      if (!results.length) return;
                      setSearchSelection((current) => (current + (event.key === "ArrowDown" ? 1 : -1) + results.length) % results.length);
                    } else if (event.key === "Enter") {
                      event.preventDefault();
                      const chosen = results[searchSelection];
                      if (chosen) openSearchedSession(chosen);
                    }
                  }} /></div>
                <div className="session-search-results" role="listbox" aria-label={t.searchDialogTitle}>
                  {searchResults().length === 0 && <Text color="var(--text-faint)" fontSize="sm" py="3">{searching ? t.noSessionMatch : t.noSessions}</Text>}
                  {searchResults().map((item, index) => <button key={item.id} type="button" role="option" aria-selected={index === searchSelection} className={`session-search-result${index === searchSelection ? " selected" : ""}`} onMouseEnter={() => setSearchSelection(index)} onClick={() => openSearchedSession(item)}>
                    <span className="session-search-title">{item.preview || item.title}</span>
                    <span className="session-search-project">{workspaces.find((project) => project.path === item.workspace)?.name ?? item.workspace}</span>
                  </button>)}
                </div>
                {paletteEntries.length > 0 && <button type="button" className="session-search-commands" onClick={() => { setSearchOpen(false); setShowPalette(true); }}>{t.commands}</button>}
              </Dialog.Body>
            </Dialog.Content>
          </Dialog.Positioner>
        </Portal>
      </Dialog.Root>
      <Dialog.Root role="alertdialog" closeOnEscape={!deletePending} closeOnInteractOutside={!deletePending} open={deleteTarget !== null} onOpenChange={(details) => { if (!details.open && !deletePending) setDeleteTarget(null); }}>
        <Portal>
          <Dialog.Backdrop bg="var(--shadow)" />
          <Dialog.Positioner>
            <Dialog.Content bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="12px" maxW="360px">
              <Dialog.Header><Dialog.Title fontSize="md">{t.deleteDialogTitle}</Dialog.Title></Dialog.Header>
              <Dialog.Body>
                <Text fontWeight="600" mb="2" overflow="hidden" textOverflow="ellipsis" whiteSpace="nowrap">{deleteTarget?.preview || deleteTarget?.title}</Text>
                <Text fontSize="sm" color="var(--text-dim)">{t.deleteConfirm}</Text>
              </Dialog.Body>
              <Dialog.Footer gap="2">
                <Button size="sm" variant="outline" borderColor="var(--border-strong)" color="var(--text)" disabled={deletePending} onClick={() => setDeleteTarget(null)}>{t.cancel}</Button>
                <Button size="sm" colorPalette="red" loading={deletePending} loadingText={t.working} disabled={busy || sessionIsRunning(deleteTarget)} onClick={() => void confirmDeleteSession()}>{t.confirmDelete}</Button>
              </Dialog.Footer>
            </Dialog.Content>
          </Dialog.Positioner>
        </Portal>
      </Dialog.Root>
      <Dialog.Root open={forkTarget !== null} initialFocusEl={() => forkTitleInput.current} closeOnEscape={!forkPending} closeOnInteractOutside={!forkPending} onOpenChange={({ open }) => { if (!open && !forkPending) setForkTarget(null); }}>
        <Portal>
          <Dialog.Backdrop bg="var(--shadow)" />
          <Dialog.Positioner>
            <Dialog.Content bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="12px" maxW="360px">
              <form onSubmit={(event) => { event.preventDefault(); void confirmFork(); }}>
                <Dialog.Header display="flex" alignItems="center" justifyContent="space-between">
                  <Dialog.Title fontSize="md">{t.forkDialogTitle}</Dialog.Title>
                  <button type="button" className="dialog-close-icon" aria-label={t.close} title={t.close} disabled={forkPending} onClick={() => setForkTarget(null)}><X size={16} aria-hidden="true" /></button>
                </Dialog.Header>
                <Dialog.Body>
                  <Text mb="3" fontSize="sm" color="var(--text-dim)" overflowWrap="anywhere">{forkTarget?.preview || forkTarget?.title}</Text>
                  <label className="fork-field">
                    <Text as="span" fontSize="sm">{t.forkTitleLabel}</Text>
                    <Input ref={forkTitleInput} mt="1" size="sm" value={forkTitle} onChange={(event) => setForkTitle(event.target.value)} readOnly={forkPending} />
                  </label>
                  <Dialog.Description mt="1" mb="3" fontSize="xs" color="var(--text-dim)">{t.forkTitleHint}</Dialog.Description>
                  <label className="fork-field">
                    <Text as="span" fontSize="sm">{t.forkWorkspaceLabel}</Text>
                    <select
                      className="fork-workspace-select"
                      aria-label={t.forkWorkspaceLabel}
                      value={forkWorkspace}
                      disabled={forkPending}
                      onChange={(event) => setForkWorkspace(event.target.value)}
                    >
                      {orderedProjects.map((project) => (
                        <option key={project.id} value={project.path}>{project.name} ({project.path})</option>
                      ))}
                      {forkTarget?.workspace && !orderedProjects.some((project) => project.path === forkTarget.workspace) && (
                        <option value={forkTarget.workspace}>{forkTarget.workspace}</option>
                      )}
                    </select>
                  </label>
                  <Text mt="1" fontSize="xs" color="var(--text-dim)">{t.forkWorkspaceHint}</Text>
                  {forkFailure && <Text role="alert" mt="2" fontSize="sm">{forkFailure}</Text>}
                </Dialog.Body>
                <Dialog.Footer gap="2">
                  <Button type="button" size="sm" variant="outline" borderColor="var(--border-strong)" color="var(--text)" disabled={forkPending} onClick={() => setForkTarget(null)}>{t.cancel}</Button>
                  <Button type="submit" size="sm" loading={forkPending} loadingText={t.working} disabled={!!forkTarget && cannotForkSession(forkTarget)}>{t.forkConfirm}</Button>
                </Dialog.Footer>
              </form>
            </Dialog.Content>
          </Dialog.Positioner>
        </Portal>
      </Dialog.Root>
      <Dialog.Root role="alertdialog" closeOnInteractOutside open={rewindPoints !== null} onOpenChange={(details) => { if (!details.open) { setRewindTarget(null); setRewindPoints(null); } }}>
        <Portal>
          <Dialog.Backdrop bg="var(--shadow)" />
          <Dialog.Positioner>
            <Dialog.Content bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="12px" maxW="480px">
              <Dialog.Header><Dialog.Title fontSize="md">{t.rewindDialogTitle}</Dialog.Title></Dialog.Header>
              <Dialog.Body>
                {rewindLoading && <Text fontSize="sm" color="var(--text-dim)">{t.rewindLoading}</Text>}
                {!rewindLoading && rewindPoints && rewindPoints.length === 0 && <Text fontSize="sm" color="var(--text-dim)">{t.rewindNoPoints}</Text>}
                {!rewindLoading && rewindPoints && rewindPoints.length > 0 && <VStack align="stretch" gap="1" maxH="40vh" overflowY="auto">
                  {rewindPoints.map((point, index) => <label key={point.turn_id ?? "beginning"} className="rewind-point" style={{ display: "flex", gap: "8px", alignItems: "baseline", cursor: "pointer" }}>
                    <input type="radio" name="rewind-point" checked={rewindSelection === index} onChange={() => { setRewindSelection(index); setRewindFiles(point.can_restore_workspace); }} />
                    <Text as="span" fontWeight="600" whiteSpace="nowrap">{point.step === 0 ? t.rewindBeginning : t.rewindStep.replace("{step}", String(point.step))}</Text>
                    <Text as="span" fontSize="xs" color="var(--text-dim)" whiteSpace="nowrap">{point.can_restore_workspace ? t.rewindFilesAvailable : t.rewindChatOnly}</Text>
                    <Text as="span" fontSize="sm" overflow="hidden" textOverflow="ellipsis" whiteSpace="nowrap">{point.snippet}</Text>
                  </label>)}
                </VStack>}
                {!rewindLoading && rewindPoints && rewindPoints[rewindSelection] && <Box mt="3">
                  <label style={{ display: "flex", gap: "8px", alignItems: "center", cursor: rewindPoints[rewindSelection].can_restore_workspace ? "pointer" : "not-allowed" }}>
                    <input type="checkbox" checked={rewindFiles && rewindPoints[rewindSelection].can_restore_workspace} disabled={!rewindPoints[rewindSelection].can_restore_workspace} onChange={(event) => setRewindFiles(event.target.checked)} />
                    <Text as="span" fontSize="sm">{rewindPoints[rewindSelection].can_restore_workspace ? t.rewindRestoreFiles : t.rewindRestoreUnavailable}</Text>
                  </label>
                  <Text mt="2" fontSize="xs" color="var(--text-dim)">{t.rewindDropHint.replace("{count}", String(rewindPoints.length - rewindSelection))}</Text>
                </Box>}
              </Dialog.Body>
              <Dialog.Footer gap="2">
                <Button size="sm" variant="outline" borderColor="var(--border-strong)" color="var(--text)" onClick={() => { setRewindTarget(null); setRewindPoints(null); }}>{t.cancel}</Button>
                <Button size="sm" colorPalette="orange" disabled={rewindLoading || !rewindPoints || !rewindPoints[rewindSelection]} onClick={() => void confirmRewind()}>{t.rewindConfirm}</Button>
              </Dialog.Footer>
            </Dialog.Content>
          </Dialog.Positioner>
        </Portal>
      </Dialog.Root>
    </Box>
    <SessionSidebarResize sidebarRef={sessionSidebarRef} hidden={isDesktop && projectsHidden} messages={t} />
    <Flex flex="1" minW="0" className="conversation-with-schedules">
    <header className="conversation-toolbar">
      <button className="mobile-session-toggle" aria-label={t.session} title={t.session} aria-expanded={mobileSessionsOpen} aria-controls="chat-session-sidebar" onClick={() => setMobileSessionsOpen((open) => !open)}><PanelLeft size={18} /></button>
      {isDesktop && <button type="button" className="desktop-toolbar-button desktop-project-toggle"
        aria-label={projectsHidden ? desktop.expandProjects : desktop.collapseProjects}
        title={projectsHidden ? desktop.expandProjects : desktop.collapseProjects}
        aria-expanded={!projectsHidden} aria-controls="chat-session-sidebar" onClick={() => setProjectsHidden((hidden) => !hidden)}><PanelLeft size={17} /></button>}
      <div className="conversation-location">
        <span className="conversation-project">
          <FolderGit2 size={14} />{workspaces.find((item) => item.path === workspace)?.name || t.appName}
          {desktopChanges.data?.branch && <span className="desktop-branch" title={desktopChanges.data.branch}><GitFork size={12} />{desktopChanges.data.branch}</span>}
        </span>
        {selectedSession?.started_by && <span className="session-lineage">{t.sessionLineage.replace("{parent}", sessions.find((item) => item.id === selectedSession.started_by)?.title || selectedSession.started_by.slice(0, 8)).replace("{time}", lineageTime(selectedSession.created_at, t))}</span>}
        <h1>{selectedSession?.title || t.newSession}</h1>
      </div>
      <div className="conversation-tools">
      <CredentialCenter language={language} />
      {workspace && runtimeActivity.attention_count > 0 && <button type="button" className="conversation-attention" aria-label={`${t.needsAttention} ${runtimeActivity.attention_count}`} onClick={() => {
        setAttentionOpen(true);
        void refreshRuntimeActivity().catch(() => undefined);
      }}>
        {t.needsAttention} <span>{runtimeActivity.attention_count}</span>
      </button>}
      {sessionId && workspace && !childReadOnly && <SessionAgentTeamToggle title={t.agentTeam} open={sidePanel === "team"}
        count={runtimeActivity.teams?.find(team => team.parent_session_id === sessionId)?.running ?? 0}
        onToggle={() => setSidePanel(open => open === "team" ? null : "team")} />}
      {sessionId && <SessionArtifactsToggle language={language} open={sidePanel === "artifacts"}
        onToggle={() => setSidePanel((open) => open === "artifacts" ? null : "artifacts")} />}
      {workspace && <DesktopChangesToggle language={language} summary={desktopChanges.data?.snapshot?.summary}
        open={changesOpen} onToggle={() => setSidePanel((open) => open === "changes" ? null : "changes")} />}
      {sessionId && <SessionCollaboration key={`peers-${sessionId}`} sessionId={sessionId} language={language} onOpenSession={(id) => void loadSession(id)} />}
      {sessionId && !childReadOnly && <SharePanel key={`share-${sessionId}`} sessionId={sessionId} language={language} open={shareOpen} onOpenChange={setShareOpen} />}
      {sessionId && <ConversationSchedules key={sessionId} sessionId={sessionId} workspace={selectedSession?.workspace ?? workspace} workspaces={workspaces} language={language} messages={t} onOpenSession={(id, turnId) => void loadSession(id, turnId ?? undefined)} />}
    </div></header>
    <Container className="conversation-stage" flex="1" minW="0" minH="0" maxW="860px" px={{ base: "4", md: "8" }} py="6" display="flex" flexDir="column">
      {sessionId && childParentId && <ChildSessionOrigin key={`origin-${sessionId}`} parentId={childParentId} parentTitle={sessions.find((item) => item.id === childParentId)?.title} childId={sessionId} readOnly={childReadOnly} detached={childDetached} language={language} onOpenSession={openRelatedSession} onRelationshipChanged={childRelationshipChanged} />}
      {chooserTarget && <ProjectFolderChooser
        project={chooserTarget}
        language={language}
        onSelect={(folderId) => {
          const folder = chooserTarget.folders.find((item) => item.id === folderId);
          if (folder) startProjectSessionInFolder(chooserTarget, folder);
        }}
        close={() => setChooserTarget(null)}
      />}
      <div className="chat-scroll-frame">
      <Box ref={chatViewportRef} className="chat-viewport" role="region" aria-label={t.chatTranscript} tabIndex={chat.length ? 0 : undefined}
        data-empty-view={!chat.length && !loadingSessionId ? true : undefined}
        flex="1" minH="0" overflowY="auto" pb="10" onScroll={handleChatScroll} onWheel={handleChatWheel}>
        {loadingSessionId && <Text role="status" color="var(--text-dim)" py="12" textAlign="center">{t.sessionLoading}</Text>}
        {!chat.length && !loadingSessionId && <Box className="chat-welcome" py={{ base: "4", md: "16" }}>
          <span className="welcome-icon"><MessageSquare size={25} /></span>
          <Heading size="2xl" mb="4">{selectedSession ? t.emptySession : showSetup ? setupText(language).title : t.welcomeTitle}</Heading>
          {!selectedSession && <Text color="var(--text-dim)">{showSetup ? setupText(language).intro : t.welcomeBody}</Text>}
          {!sessionId && !busy && <WelcomeProjects projects={orderedProjects} currentProjectId={projectGroup(workspace)} messages={t}
            onSelect={startProjectSession} onAdd={projectsWritable ? beginAddProject : undefined} />}
        </Box>}
        <div ref={chatContentRef}>
        <VStack className="chat-timeline" align="stretch" gap="3">
          {hiddenRounds > 0 && <button type="button" className="chat-archive" onClick={loadEarlierChat}>{t.chatArchive.replace("{count}", String(hiddenRounds))}</button>}
          {chatRows}
        </VStack>
        <RuntimeHumanGates gates={visibleHumanGates} messages={t} language={language} onApproval={resolveRuntimeApproval} onAnswer={answerRuntimeQuestion} />
        <IndependentTasks sessionId={sessionId || null} language={language} />
        {showChildProposals && <ChildSessions key={`children-${sessionId}`} sessionId={sessionId} language={language} onOpenSession={openRelatedSession} onRelationshipChanged={childRelationshipChanged} onContinueHere={continueChildProposalHere} inlineProposalIds={inlineProposalIds} />}
        {error && <Box className="request-error"><Text role="alert">{error}</Text>{runtimeFailure && <RuntimeFailureDetails key={`${runtimeFailure.sessionId}:${runtimeFailure.taskId}`} sessionId={runtimeFailure.sessionId} taskId={runtimeFailure.taskId} messages={t} />}</Box>}
        </div>
      </Box>
      {chatSelection && (
        <PluginMenuPopup
          entries={chatSelectionEntries}
          x={chatSelection.x}
          y={chatSelection.y}
          selectionActions={{
            label: t.chatSelectionActions,
            focusFirst: chatSelection.focusFirst,
            restoreFocus: focusChatViewport,
            buttons: [
              { label: t.copyCode, icon: <Copy size={14} aria-hidden="true" />, run: () => void copyChatSelection(chatSelection.text) },
              { label: t.chatAddToTask, icon: <Quote size={14} aria-hidden="true" />, run: () => addChatSelectionToTask(chatSelection.text) },
            ],
          }}
          onRun={(entry) => void runMenuEntry(entry, { text: chatSelection.text.trim().slice(0, 4000), source: "chat.selection" })}
          onClose={() => setChatSelection(null)}
        />
      )}
      {chat.length > 0 && showJumpToLatest && <button type="button" className="chat-jump-latest"
        aria-label={t.chatJumpToLatest} title={t.chatJumpToLatest} onClick={jumpToLatestChat}>
        <img src={chatScrollRocket} alt="" draggable={false} />
      </button>}
      </div>
      <RuntimeQueue key={sessionId ?? "new"} sessionId={sessionId || null} language={language} />
      {selectionNotice && <Text className="selection-notice" role="status">{selectionNotice}</Text>}
      {submissionNotice?.sessionId === sessionId && <Text className="selection-notice" role="status">{submissionNotice.text}</Text>}
      <GoalModeControl key={desktopDraftId(workspace, sessionId)} goal={goal} enabled={goalEnabled} messages={t} />
      <WorkspaceVerificationBanner
        workspace={workspace}
        language={language}
        status={workspaceVerification?.workspace === workspace ? workspaceVerification.status : null}
        onUpdated={(next) => setWorkspaceVerification({ workspace, status: next })}
        onDismissRecovered={() => setWorkspaceVerification(null)}
      />
      <DesktopUpdateBanner messages={t} enabled={isDesktop} />
      <SmartApprovalTip language={language}
        visible={Boolean(sessionId && chat.length && projectsWritable && !loadingSessionId && !childReadOnly
          && !selectedSession?.archived && !selectedSession?.active && !busy && !visibleHumanGates.length
          && !hasComposerDraft && !readingFiles && !permissionsOpen && !modelOpen && !selectionNotice && !error
          && workspacePolicy !== "read_only" && (approvalMode ?? workspacePolicy) === "strict")}
        onReview={() => { setSmartPreviewFor(sessionId); setPermissionsOpen(true); }} />
    <UsageTipStrip language={language} messages={t} enabled={usageTipsEnabled} suppressed={Boolean(hasComposerDraft || references.query || commandMatches.length > 0 || (skillQuery !== undefined && !skillPickerDismissed) || visibleHumanGates.length > 0 || permissionsOpen || modelOpen || selectionNotice || error || readingFiles || (busy && needsActivityStrip(activity || t.thinking, chat.find((message) => message.id === activeRunRef.current)?.steps ?? [], t.thinking)))} />
      <Box className="composer-shell">
        {references.query && <ComposerReferences entries={references.entries} selected={references.selected} status={references.status} messages={t} choose={chooseReference} />}
        {busy && needsActivityStrip(activity || t.thinking, chat.find((message) => message.id === activeRunRef.current)?.steps ?? [], t.thinking) && <Flex className="thinking-strip"><Box className="thinking-pulse" /><Text title={activity}>{activity || t.thinking}</Text></Flex>}
        {commandMatches.length > 0 && <Box className="suggestions"><Text className="suggestion-title">{t.commands}</Text>{commandMatches.map((command) => <button key={command} type="button" onMouseDown={(event) => { event.preventDefault(); if (command === "/permissions" || command === "/model") void send(command); else setPrompt(command); }}>{command}</button>)}</Box>}
        {skillQuery !== undefined && !skillPickerDismissed && <Box className="suggestions"><Text className="suggestion-title">{t.skills}</Text><Input className="skill-search" size="sm" value={skillSearch} onChange={(event) => setSkillSearch(event.target.value)} placeholder={t.searchSkills} aria-label={t.searchSkills} />{skillMatches.length ? skillMatches.map((skill, index) => <button key={skill.identifier} type="button" aria-selected={index === skillSelected} onMouseDown={(event) => { event.preventDefault(); chooseSkill(skill); }}><strong>${skill.identifier}</strong><small>{skill.name} · {skill.description}</small></button>) : <Text className="suggestion-empty">{t.noSkills}</Text>}</Box>}
        {enqueueButton.visible && <button type="button" className="queue-enqueue" title={enqueueButton.enabled ? queueText("enqueue", language) : queueText("enqueueNeedsSession", language)} disabled={!enqueueButton.enabled || readingFiles} onClick={() => { void enqueueDraft(); }}><ListPlus size={15} />{queueText("enqueue", language)}</button>}
        <AttachmentManager items={attachments} onChange={setAttachments} language={language} />
        {fileUploadError && <Text role="alert" className="composer-file-error">{fileUploadError}</Text>}
        <ComposerReferenceChips items={draftReferences} messages={t} remove={(id) => { removeReference(id); focusComposer(); }} />
        {ghostSuggestion && <Box className="input-suggestion" aria-hidden="true" pt={attachments.length ? "2" : "4"}><Text as="span">{ghostSuggestion}</Text><Text as="span" className="input-suggestion-hint">{t.inputSuggestionAccept}</Text></Box>}
        <Textarea ref={promptRef} value={prompt} onPaste={handlePaste} onChange={(event) => { setPrompt(event.target.value, event.target.selectionEnd); setComposerCursor(event.target.selectionStart); setSkillPickerDismissed(false); references.update(event.target.value, event.target.selectionStart); }} onSelect={(event) => { const field = event.currentTarget; setComposerCursor(field.selectionStart); setSkillPickerDismissed(false); if (!references.query || field.selectionStart !== references.query.cursor) references.update(field.value, field.selectionStart); }} onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Backspace" && !event.metaKey && !event.ctrlKey && !event.altKey) {
            const field = event.currentTarget;
            const selected = backspaceDraftReference(composerDraft, field.selectionStart, field.selectionEnd);
            if (selected) { event.preventDefault(); removeReference(selected.id); return; }
          }
          if (skillMention && !skillPickerDismissed) {
            if (event.key === "Escape") { event.preventDefault(); setSkillPickerDismissed(true); setSkillSearch(""); return; }
            if (skillMatches.length && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
              event.preventDefault();
              setSkillSelected((current) => (current + (event.key === "ArrowUp" ? -1 : 1) + skillMatches.length) % skillMatches.length);
              return;
            }
            if (skillMatches.length && ["Enter", "Tab"].includes(event.key) && !event.shiftKey) {
              event.preventDefault();
              chooseSkill(skillMatches[skillSelected]);
              return;
            }
          }
          if (references.query) {
            if (event.key === "Escape") { event.preventDefault(); references.dismiss(); return; }
            if (references.entries.length && ["ArrowUp", "ArrowDown", "Tab", "Enter"].includes(event.key) && !event.shiftKey) {
              event.preventDefault();
              if (event.key === "ArrowUp" || event.key === "ArrowDown") references.setSelected((references.selected + (event.key === "ArrowUp" ? -1 : 1) + references.entries.length) % references.entries.length);
              else chooseReference(references.entries[references.selected]);
              return;
            }
            if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); return; }
          }
          if (event.key === "Tab" && !event.shiftKey && ghostSuggestion) { event.preventDefault(); setPrompt(ghostSuggestion); inputSuggestion.accept(); return; }
          if (event.key === "Escape" && ghostSuggestion) { event.preventDefault(); inputSuggestion.clear("dismissed"); return; }
          // ⌘Enter（macOS）与 Ctrl+Enter 都是「先入队、以后再发」，普通 Enter 仍立即发送。
          if (event.key === "Enter" && !event.shiftKey && (event.metaKey || event.ctrlKey)) { event.preventDefault(); void enqueueDraft(); return; }
          if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); void send(); }
        }} aria-description={ghostSuggestion ? `${ghostSuggestion} · ${t.inputSuggestionAccept}` : undefined} placeholder={ghostSuggestion ? "" : busy ? t.steerPlaceholder : t.promptPlaceholder} minH="104px" maxH="240px" resize="vertical" border="0" outline="none" lineHeight="1.5" _focus={{ boxShadow: "none", outline: "none" }} _focusVisible={{ boxShadow: "none", outline: "none" }} px="4" pt={attachments.length || draftReferences.length ? "2" : "4"} pb="12" />
        <input ref={fileInputRef} type="file" accept={COMPOSER_FILE_ACCEPT} multiple hidden onChange={(event) => void attachSelectedFiles(event)} />
        <div className="composer-tools">
          <button type="button" className="composer-tool" title={t.composerAddFiles} aria-label={t.composerAddFiles}
            disabled={readingFiles || attachments.length >= MAX_ATTACHMENTS || selectedSession?.archived}
            onClick={() => fileInputRef.current?.click()}><Plus size={17} aria-hidden="true" /></button>
          {composerEntries.length > 0 && <button type="button" className="composer-tool" title={t.pluginComposerMore} aria-label={t.pluginComposerMore}
            onClick={(event) => {
              const rect = event.currentTarget.getBoundingClientRect();
              setPopup({ entries: composerEntries, x: rect.left, y: rect.top - 8, args: {} });
            }}><Ellipsis size={17} aria-hidden="true" /></button>}
          {readingFiles ? <Text role="status" className="composer-file-status">{t.composerReadingFiles}</Text>
            : <Text className={`send-hint ${busy ? "busy" : "idle"}`}>{busy ? attachments.length ? queueText("composerHint", language) : t.hintBusy : t.hintIdle}</Text>}
        </div>
        <Button aria-label={busy ? t.stop : t.send} title={busy ? t.stop : t.send} className={`send-button ${busy ? "stop" : ""}`} onClick={busy ? () => void stop() : () => void send()} disabled={!busy && (!hasComposerDraft || readingFiles || selectedSession?.archived)}>{busy ? <Box className="stop-icon" /> : <Text className="send-icon">↑</Text>}</Button>
      </Box>
      <div className="composer-control-row">
        <div className="composer-control-items">
          {/* 还没建会话也要能选：这两个面板在没有会话时只存草稿，跟着第一条消息一起交出去。 */}
          <ModelPicker key={`model-${sessionId || "draft"}`} sessionId={sessionId || null} language={language} current={sessionId ? sessionModel : draftModel?.model ?? null} currentProviderId={sessionId ? sessionModelProviderId : draftModel?.providerId ?? null} open={modelOpen} onOpenChange={setModelOpen} onPicked={(model, providerId) => { setSessionModel(model); if (sessionId) setSessionModelProviderId(providerId); else setDraftModel({ model, providerId }); }} onApplied={showSelectionNotice} />
          <ReasoningPicker key={`reasoning-${sessionId || "draft"}`} sessionId={sessionId || null} language={language} current={sessionId ? sessionReasoningLevel : null} currentProviderId={sessionId ? sessionModelProviderId : draftModel?.providerId ?? null} onChanged={setSessionReasoningLevel} onApplied={showSelectionNotice} />
          <PermissionsPanel key={`permissions-${sessionId || "draft"}`} sessionId={sessionId || null} language={language} messages={t} override={approvalMode} workspaceAccess={workspacePolicy} open={permissionsOpen}
            reviewSmart={smartPreviewFor === sessionId}
            onOpenChange={(open) => {
              setPermissionsOpen(open);
              if (!open) setSmartPreviewFor(null);
              if (open && sessionId) void refreshApprovalMode(sessionId);
            }} onSaved={setApprovalMode} onApplied={showSelectionNotice} />
        </div>
      </div>
      <QuickSettings messages={t} language={language} onLanguageChange={setLanguage} theme={theme} onThemeChange={setTheme} usageTipsEnabled={usageTipsEnabled} onUsageTipsChange={handleUsageTipsChange} onCheckUpdates={isDesktop ? checkDesktopUpdates : undefined} />
    </Container>
    </Flex>
    {workspace && changesOpen && <DesktopChangesPanel key={desktopDraftId(workspace, sessionId)}
      workspace={workspace} session={sessionId} language={language} query={desktopChanges}
      folders={workspaces.filter(item => item.approval_mode_configured !== false || item.access === "read_only").map(item => item.path)} onAddProject={projectsWritable && !busy && !hasComposerDraft && !readingFiles ? beginAddProject : undefined} onClose={() => setSidePanel(null)} />}
    {sessionId && workspace && !childReadOnly && sidePanel === "team" &&
      <SessionAgentTeam key={sessionId} session={sessionId} workspace={workspace} activity={runtimeActivity}
        language={language} messages={t} onRefresh={refreshRuntimeActivity} onClose={() => setSidePanel(null)} />}
    {sessionId && sidePanel === "artifacts" && <SessionArtifactsPanel session={sessionId} language={language}
      busy={busy || !!selectedSession?.active} onClose={() => setSidePanel(null)} />}
    {pluginOverlays}
  </Flex><AppToast toast={toast} closeLabel={t.close} onClose={dismissToast} /></Box>;
}
