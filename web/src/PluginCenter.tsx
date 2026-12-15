// 插件中心：装了什么、要什么权限、批没批准、开没开。
//
// 界面上最重要的一件事是**让权限在点头之前看得见**。所以未批准的插件不是一个
// 灰掉的开关，而是一段说清"它要什么、来自哪里、内容指纹是多少"的文字，
// 加一个明确的批准动作。批准与启用分成两步也是有意的：批准是对内容的判断，
// 启用是对此刻要不要跑的判断。

import { useState } from "react";
import { Box, Button, Flex, Heading, Text } from "@chakra-ui/react";
import type { Language, Messages } from "./i18n";
import { pluginInstallMessages } from "./pluginInstallMessages";
import {
  approvePlugin,
  installPlugin,
  pluginRevision,
  PluginRequestError,
  setPluginEnabled,
  setPluginRail,
  shownInRail,
  uninstallPlugin,
  type PluginFailureView,
  type PluginInstallResult,
  type PluginView,
} from "./plugins";
import { PluginInstaller } from "./PluginInstaller";
import { PluginSettings } from "./PluginSettings";

type Props = {
  plugins: PluginView[];
  failures: PluginFailureView[];
  messages: Messages;
  language: Language;
  installAvailable: boolean;
  reviewAvailable: boolean;
  reviewFetching: boolean;
  onChanged: () => Promise<void>;
};

function permissionLabel(messages: Messages, permission: string): string {
  const table: Record<string, string> = {
    "conversation.read": messages.pluginPermConversationRead,
    "conversation.write": messages.pluginPermConversationWrite,
    "ai.image": messages.pluginPermAiImage,
    "skills.read": messages.pluginPermSkillsRead,
    "workspace.read": messages.pluginPermWorkspaceRead,
    "workspace.write": messages.pluginPermWorkspaceWrite,
    "runtime.activity.read": messages.pluginPermRuntimeActivityRead,
    "runtime.activity.control": messages.pluginPermRuntimeActivityControl,
    "process.execute": messages.pluginPermProcessExecute,
    "network.access": messages.pluginPermNetworkAccess,
    "credentials.use": messages.pluginPermCredentialsUse,
    "ai.chat": messages.pluginPermAiChat,
    "providers.read": messages.pluginPermProvidersRead,
    "clipboard.write": messages.pluginPermClipboardWrite,
    notifications: messages.pluginPermNotifications,
  };
  return table[permission] ?? permission;
}

function gapLabel(messages: Messages, reason: string): string {
  const table: Record<string, string> = {
    "never-approved": messages.pluginGapNeverApproved,
    "version-changed": messages.pluginGapVersionChanged,
    "digest-changed": messages.pluginGapDigestChanged,
    "source-changed": messages.pluginGapSourceChanged,
    "new-permissions": messages.pluginGapNewPermissions,
  };
  return table[reason] ?? reason;
}

export function PluginCenter({ plugins, failures, messages, language, installAvailable, reviewAvailable, reviewFetching, onChanged }: Props) {
  const copy = pluginInstallMessages[language];
  const [busy, setBusy] = useState<"install" | "action" | null>(null);
  const [result, setResult] = useState<PluginInstallResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);

  const install = async (source: File | string) => {
    setBusy("install");
    setConfirmRemove(null);
    setResult(null);
    setError(null);
    try {
      const receipt = await installPlugin(source);
      setResult(receipt);
      await onChanged();
    } finally {
      setBusy(null);
    }
  };

  const act = async (work: () => Promise<unknown>) => {
    setBusy("action");
    setResult(null);
    setError(null);
    try {
      await work();
      await onChanged();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setBusy(null);
    }
  };

  const approve = (plugin: PluginView) => {
    const { id, version, source, digest } = plugin;
    if (busy || !reviewAvailable || !digest) return;
    void act(async () => {
      try {
        await approvePlugin(id, { version, source, digest });
      } catch (reason) {
        if (!(reason instanceof PluginRequestError) || reason.status !== 409) throw reason;
        setError(messages.pluginReviewChanged);
      }
    });
  };

  return (
    <Box className="plugin-center">
      <Heading size="lg" mb="1">
        {messages.pluginCenter}
      </Heading>
      <Text className="plugin-center-hint">{messages.pluginCenterHint}</Text>
      {installAvailable ? (
        <PluginInstaller
          copy={copy}
          disabled={busy !== null || (!reviewAvailable && !reviewFetching)}
          pending={busy === "install"}
          result={result}
          installed={plugins.find((plugin) => plugin.id === result?.id)}
          onInstall={install}
        />
      ) : reviewAvailable && <Text className="plugin-center-hint">{copy.localOnly}</Text>}
      {error && (
        <Text className="plugin-error" role="alert">
          {error}
        </Text>
      )}

      {!reviewFetching && !reviewAvailable && (
        <Flex align="center" gap="2" wrap="wrap" mb="3">
          <Text className="plugin-gap" role="status">{copy.listFailed}</Text>
          <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => void onChanged()}>
            {messages.pluginRefreshReview}
          </Button>
        </Flex>
      )}

      {reviewAvailable && plugins.length === 0 && (
        <Box className="plugin-card">
          <Text color="var(--text-dim)">{messages.pluginNoneInstalled}</Text>
        </Box>
      )}

      {plugins.map((plugin) => {
        const permissions = plugin.permissions.length ? plugin.permissions : plugin.inferred_permissions;
        const restoring = plugin.overrides_builtin === true;
        const isBusy = busy !== null;
        const canRemove = installAvailable && (restoring || (plugin.source === "shared" && !plugin.builtin));
        return (
          <Box key={pluginRevision(plugin)} id={"plugin-card-" + plugin.id} tabIndex={-1} className="plugin-card">
            <Flex justify="space-between" align="flex-start" gap="3" wrap="wrap">
              <Box flex="1" minW="min(240px, 100%)">
                <Flex align="baseline" gap="2" wrap="wrap">
                  <Text className="plugin-card-name">{plugin.name}</Text>
                  <Text className="plugin-card-version">{plugin.version}</Text>
                  <Text className="plugin-card-source">{plugin.source}</Text>
                  {(restoring || plugin.builtin) && (
                    <span className="plugin-chip">{restoring ? copy.override : copy.builtin}</span>
                  )}
                </Flex>
                {plugin.description && <Text className="plugin-card-about">{plugin.description}</Text>}
                <Flex className="plugin-chip-row" wrap="wrap">
                  {permissions.length === 0 && <span className="plugin-chip quiet">{messages.pluginPermNone}</span>}
                  {permissions.map((permission) => (
                    <span key={permission} className="plugin-chip">
                      {permissionLabel(messages, permission)}
                    </span>
                  ))}
                  {plugin.mcp_servers.map((server) => (
                    <span key={server} className="plugin-chip mcp">
                      MCP · {server}
                    </span>
                  ))}
                  {/* 包照装，但这几条本宿主还没实现。说出来，总比让用户
                      点一个永远没反应的按钮强。 */}
                  {plugin.unsupported.map((item) => (
                    <span key={item} className="plugin-chip quiet">
                      {messages.pluginUnsupported} · {item}
                    </span>
                  ))}
                </Flex>
                {plugin.destinations.length > 0 && (
                  <Text className="plugin-card-meta">
                    {messages.pluginContributes}: {plugin.destinations.map((item) => item.title).join(" · ")}
                  </Text>
                )}
                {plugin.digest && (
                  <Text className="plugin-card-digest" title={plugin.digest}>
                    {plugin.digest}
                  </Text>
                )}
              </Box>

              <Flex direction="column" gap="2" align="stretch" minW="min(180px, 100%)" maxW="100%">
                {plugin.approval_gap ? (
                  <>
                    <Text className="plugin-gap">
                      {gapLabel(messages, plugin.approval_gap.reason)}
                      {plugin.approval_gap.detail ? ` · ${plugin.approval_gap.detail}` : ""}
                    </Text>
                    <Button
                      size="sm"
                      className="plugin-primary-button"
                      disabled={busy !== null || !reviewAvailable || !plugin.digest}
                      onClick={() => approve(plugin)}
                    >
                      {messages.pluginApprove}
                    </Button>
                    {reviewAvailable && !plugin.digest && (
                      <Button size="sm" variant="outline" disabled={isBusy} onClick={() => void onChanged()}>
                        {messages.pluginRefreshReview}
                      </Button>
                    )}
                  </>
                ) : (
                  <Button
                    size="sm"
                    variant="outline"
                    borderColor="var(--border-strong)"
                    color="var(--text)"
                    disabled={isBusy}
                    onClick={() => void act(() => setPluginEnabled(plugin.id, !plugin.enabled))}
                  >
                    {plugin.enabled ? messages.pluginDisable : messages.pluginEnable}
                  </Button>
                )}
                {plugin.destinations.length > 0 && (
                  <Button
                    size="sm"
                    variant="outline"
                    borderColor="var(--border-strong)"
                    color="var(--text)"
                    disabled={isBusy}
                    aria-pressed={plugin.destinations.some(shownInRail)}
                    onClick={() => void act(() => setPluginRail(plugin.id, !plugin.destinations.some(shownInRail)))}
                  >
                    {plugin.destinations.some(shownInRail) ? messages.pluginRailShown : messages.pluginRailHidden}
                  </Button>
                )}
                {canRemove &&
                  (confirmRemove === pluginRevision(plugin) ? (
                    <Flex gap="1" wrap="wrap">
                      {restoring && <Text className="plugin-gap" flexBasis="100%" maxW="28ch">{copy.restoreHint}</Text>}
                      <Button size="xs" variant="ghost" onClick={() => setConfirmRemove(null)}>
                        {messages.cancel}
                      </Button>
                      <Button
                        size="xs"
                        colorPalette="red"
                        disabled={isBusy || !reviewAvailable}
                        onClick={() =>
                          void act(async () => {
                            await uninstallPlugin(plugin.id);
                            setConfirmRemove(null);
                          })
                        }
                      >
                        {restoring ? copy.restoreConfirm : messages.pluginRemoveConfirm}
                      </Button>
                    </Flex>
                  ) : (
                    <Button size="xs" variant="ghost" color="var(--text-dim)" disabled={isBusy || !reviewAvailable} onClick={() => setConfirmRemove(pluginRevision(plugin))}>
                      {restoring ? copy.restore : messages.pluginRemove}
                    </Button>
                  ))}
              </Flex>
            </Flex>

            {plugin.settings.length > 0 && (
              <PluginSettings plugin={plugin} messages={messages} onChanged={onChanged} disabled={isBusy} />
            )}
          </Box>
        );
      })}

      {failures.length > 0 && (
        <Box className="plugin-card">
          <Text className="plugin-card-name">{messages.pluginLoadFailures}</Text>
          {failures.map((failure) => (
            <Text key={`${failure.path}-${failure.reason}`} className="plugin-card-about">
              {failure.path} — {failure.reason}
            </Text>
          ))}
        </Box>
      )}
    </Box>
  );
}
