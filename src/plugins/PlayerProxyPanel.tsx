import { useCallback, useEffect, useId, useRef, useState } from "react";
import { Button, GlassNativeSelect, IconButton } from "../components/ui";
import LoadingStatus from "../components/LoadingStatus";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_DIALOG_OPTICS, FREETV_INPUT_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { IClose } from "../icons";
import { registerBackHandler } from "../back";
import {
  pluginCommand,
  pluginError,
  type InstalledPlugin,
  type PluginProxyMode,
  type ProxyConfig,
  type ProxyPolicy,
  type ProxySource,
} from "./client";
import { useHost } from "./HostContext";
import {
  isProxyPolicy,
  PROXY_POLICY_LABELS,
  PROXY_SOURCE_LABELS,
  PROXY_SOURCES,
  ProxyDialog,
} from "./ProxySettings";
import { ProxyNodeGroups, useProxyNodeTest } from "./ProxyNodeGroups";

function followAppLabel(plugin: InstalledPlugin, config: ProxyConfig | null) {
  if (config) return `跟随应用（${PROXY_POLICY_LABELS[config.policy]}）`;
  const effective = plugin.defaultProxyPolicy === "auto"
    ? "自动"
    : plugin.defaultProxyEnabled
      ? "使用默认代理"
      : "直连";
  return `跟随应用（${effective}）`;
}

function isProxyMode(value: string): value is PluginProxyMode {
  return value === "default" || isProxyPolicy(value);
}

function usePlayerProxy(pluginId?: string) {
  const { plugins, reload } = useHost();
  const plugin = pluginId ? plugins.find(item => item.meta.id === pluginId) : undefined;
  const [config, setConfig] = useState<ProxyConfig | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const mounted = useRef(true);

  const loadConfig = useCallback(async () => {
    try {
      const next = await pluginCommand<ProxyConfig>("proxy.get");
      if (mounted.current) setConfig(next);
    } catch (failure) {
      if (mounted.current) setError(pluginError(failure));
    } finally {
      if (mounted.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    void loadConfig();
    const onChanged = () => { void loadConfig(); };
    window.addEventListener("hpp.proxy.changed", onChanged);
    return () => {
      mounted.current = false;
      window.removeEventListener("hpp.proxy.changed", onChanged);
    };
  }, [loadConfig]);

  const runMutation = async (work: () => Promise<void>, successText: string) => {
    if (busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await work();
      if (mounted.current) setNotice(successText);
    } catch (failure) {
      if (mounted.current) setError(pluginError(failure));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const setPluginMode = (mode: PluginProxyMode) => {
    if (!plugin || mode === plugin.proxyMode) return;
    void runMutation(async () => {
      await pluginCommand<InstalledPlugin>("proxy.plugin.set", { id: plugin.meta.id, mode });
      await reload();
    }, "已切换片源代理");
  };

  const saveAppConfig = (
    next: { source: ProxySource; policy: ProxyPolicy; url?: string; profileId?: string; nodes?: Record<string, string> },
    successText = "代理设置已更新",
  ) => {
    void runMutation(async () => {
      const payload: Record<string, unknown> = {
        source: next.source,
        policy: next.policy,
        url: next.source === "custom" ? (next.url ?? "") : "",
      };
      if (next.profileId) payload.profileId = next.profileId;
      if (next.nodes !== undefined) {
        payload.nodes = next.nodes;
      } else if (!next.profileId && config?.profile?.nodes) {
        payload.nodes = config.profile.nodes;
      }
      const saved = await pluginCommand<ProxyConfig>("proxy.set", payload);
      if (mounted.current) setConfig(saved);
    }, successText);
  };

  return {
    plugin,
    config,
    setConfig,
    loading,
    busy,
    error,
    setError,
    notice,
    setNotice,
    setPluginMode,
    saveAppConfig,
  };
}

export function PlayerProxyQuickSelect({ pluginId }: { pluginId?: string }) {
  const { plugin, config, busy, setPluginMode, saveAppConfig } = usePlayerProxy(pluginId);

  if (plugin) {
    return (
      <label>
        代理访问
        <GlassNativeSelect
          forcedTheme="dark"
          aria-label="当前片源代理"
          value={plugin.proxyMode}
          disabled={busy}
          onChange={event => {
            const mode = event.target.value;
            if (isProxyMode(mode)) setPluginMode(mode);
          }}
        >
          <option value="default">{followAppLabel(plugin, config)}</option>
          <option value="direct">直连</option>
          <option value="proxy">使用代理</option>
          <option value="auto">自动</option>
        </GlassNativeSelect>
      </label>
    );
  }

  if (!config) return null;

  return (
    <label>
      默认选路
      <GlassNativeSelect
        forcedTheme="dark"
        aria-label="默认选路"
        value={config.policy}
        disabled={busy}
        onChange={event => {
          const policy = event.target.value;
          if (!isProxyPolicy(policy) || policy === config.policy) return;
          saveAppConfig({ source: config.source, policy, url: config.url });
        }}
      >
        {Object.entries(PROXY_POLICY_LABELS).map(([value, label]) => (
          <option key={value} value={value}>{label}</option>
        ))}
      </GlassNativeSelect>
    </label>
  );
}

export function ContentPluginProxySelect({ pluginId }: { pluginId: string }) {
  const { plugin, config, busy, error, setPluginMode } = usePlayerProxy(pluginId);
  if (!plugin) return null;
  return (
    <div>
      <label>
        代理访问
        <select
          aria-label="当前片源代理"
          disabled={busy}
          value={plugin.proxyMode}
          onChange={event => {
            const mode = event.target.value;
            if (isProxyMode(mode)) setPluginMode(mode);
          }}
        >
          <option value="default">{followAppLabel(plugin, config)}</option>
          <option value="direct">直连</option>
          <option value="proxy">使用代理</option>
          <option value="auto">自动</option>
        </select>
      </label>
      {error && <span role="alert">{error}</span>}
    </div>
  );
}

export function PlayerProxyPanel({
  pluginId,
  onRetry,
  surface = "player",
}: {
  pluginId?: string;
  onRetry?: () => void;
  surface?: "player" | "dialog";
}) {
  const { theme: appTheme } = useGlassPreferences();
  const forcedTheme = surface === "player" ? "dark" : undefined;
  const inputTheme = forcedTheme ?? appTheme;
  const {
    plugin,
    config,
    setConfig,
    loading,
    busy,
    error,
    setError,
    notice,
    setNotice,
    setPluginMode,
    saveAppConfig,
  } = usePlayerProxy(pluginId);
  const urlInputId = useId();
  const [sourceDraft, setSourceDraft] = useState<ProxySource | null>(null);
  const [customUrl, setCustomUrl] = useState("");
  const [advancedOpen, setAdvancedOpen] = useState(false);

  useEffect(() => {
    if (!config) return;
    setSourceDraft(config.source);
    setCustomUrl(config.url);
  }, [config]);

  const activeSource = sourceDraft ?? config?.source ?? "system";
  const nodeTest = useProxyNodeTest({
    profile: activeSource === "builtin" ? (config?.profile ?? null) : null,
    profileId: activeSource === "builtin" ? (config?.activeProfileId ?? config?.profile?.id) : undefined,
  });
  const openAdvanced = () => {
    nodeTest.stopTest();
    setAdvancedOpen(true);
  };

  return (
    <div className="hg-player-proxy" data-surface={surface}>
      {plugin && (
        <section className="hg-player-proxy-section" aria-label="当前片源代理">
          <label className="hg-player-proxy-field">
            <span>当前片源（{plugin.meta.name}）</span>
            <GlassNativeSelect
              forcedTheme={forcedTheme}
              aria-label="当前片源代理"
              value={plugin.proxyMode}
              disabled={busy}
              onChange={event => {
                const mode = event.target.value;
                if (isProxyMode(mode)) setPluginMode(mode);
              }}
            >
              <option value="default">{followAppLabel(plugin, config)}</option>
              <option value="direct">直连</option>
              <option value="proxy">使用代理</option>
              <option value="auto">自动</option>
            </GlassNativeSelect>
          </label>
        </section>
      )}

      {loading && !config ? (
        <LoadingStatus media={surface === "player"}>正在读取代理设置…</LoadingStatus>
      ) : config && (
        <section className="hg-player-proxy-section" aria-label="应用代理设置">
          <label className="hg-player-proxy-field">
            <span>代理来源</span>
            <GlassNativeSelect
              forcedTheme={forcedTheme}
              aria-label="代理来源"
              value={activeSource}
              disabled={busy}
              onChange={event => {
                const nextSource = event.target.value as ProxySource;
                if (nextSource !== "builtin") nodeTest.stopTest();
                setSourceDraft(nextSource);
                setError("");
                setNotice("");
                if (nextSource === "builtin" && !config.profile) {
                  openAdvanced();
                  return;
                }
                if (nextSource === "custom" && !customUrl.trim()) {
                  return;
                }
                saveAppConfig({
                  source: nextSource,
                  policy: config.policy,
                  url: nextSource === "custom" ? customUrl : config.url,
                });
              }}
            >
              {PROXY_SOURCES.filter(source => source !== "builtin" || config.builtinAvailable).map(source => (
                <option key={source} value={source}>{PROXY_SOURCE_LABELS[source]}</option>
              ))}
            </GlassNativeSelect>
          </label>

          <label className="hg-player-proxy-field">
            <span>默认选路</span>
            <GlassNativeSelect
              forcedTheme={forcedTheme}
              aria-label="默认选路"
              value={config.policy}
              disabled={busy}
              onChange={event => {
                const nextPolicy = event.target.value;
                if (!isProxyPolicy(nextPolicy) || nextPolicy === config.policy) return;
                if (activeSource === "builtin" && !config.profile) {
                  setError("请先导入内置代理配置");
                  return;
                }
                if (activeSource === "custom" && !customUrl.trim()) {
                  setError("请先填写自定义代理地址");
                  return;
                }
                saveAppConfig({
                  source: activeSource,
                  policy: nextPolicy,
                  url: activeSource === "custom" ? customUrl : config.url,
                });
              }}
            >
              {Object.entries(PROXY_POLICY_LABELS).map(([value, label]) => (
                <option key={value} value={value}>{label}</option>
              ))}
            </GlassNativeSelect>
          </label>

          {activeSource === "custom" && (
            <form
              className="hg-player-proxy-custom"
              onSubmit={event => {
                event.preventDefault();
                saveAppConfig({
                  source: "custom",
                  policy: config.policy,
                  url: customUrl,
                });
              }}
            >
              <label htmlFor={urlInputId}>代理地址</label>
              <div className="hg-player-proxy-custom-row">
                <GlassInput
                  id={urlInputId}
                  data-theme={inputTheme}
                  blur={6}
                  tint={inputTheme === "dark" ? 0.62 : 0.82}
                  optics={FREETV_INPUT_OPTICS}
                  size="sm"
                  className="w-full"
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder="http://127.0.0.1:7890"
                  value={customUrl}
                  disabled={busy}
                  onValueChange={value => {
                    setCustomUrl(value);
                    setError("");
                    setNotice("");
                  }}
                />
                <Button size="sm" variant="primary" type="submit" disabled={busy || !customUrl.trim()}>
                  应用
                </Button>
              </div>
            </form>
          )}

          {activeSource === "builtin" && (
            <div className="hg-player-proxy-builtin">
              {config.profile ? (
                <>
                  {config.profiles.length > 1 ? (
                    <div className="hg-player-proxy-profile is-selectable">
                      <label className="hg-player-proxy-field hg-player-proxy-profile-select">
                        <span>代理配置</span>
                        <GlassNativeSelect
                          forcedTheme={forcedTheme}
                          aria-label="代理配置"
                          value={config.activeProfileId ?? config.profile.id}
                          disabled={busy}
                          onChange={event => {
                            const nextId = event.target.value;
                            if (!nextId || nextId === (config.activeProfileId ?? config.profile?.id)) return;
                            const nextName = config.profiles.find(item => item.id === nextId)?.name;
                            nodeTest.stopTest();
                            saveAppConfig(
                              {
                                source: "builtin",
                                policy: config.policy,
                                profileId: nextId,
                              },
                              nextName ? `已切换至 ${nextName}` : "已切换代理配置",
                            );
                          }}
                        >
                          {config.profiles.map(item => (
                            <option key={item.id} value={item.id}>{item.name}</option>
                          ))}
                        </GlassNativeSelect>
                      </label>
                      <Button size="sm" disabled={busy} onClick={openAdvanced}>
                        管理配置
                      </Button>
                    </div>
                  ) : (
                    <div className="hg-player-proxy-profile">
                      <span>{config.profile.name}</span>
                      <Button size="sm" disabled={busy} onClick={openAdvanced}>
                        管理配置
                      </Button>
                    </div>
                  )}
                  <ProxyNodeGroups
                    compact
                    forcedTheme={forcedTheme}
                    profile={config.profile}
                    disabled={busy}
                    results={nodeTest.results}
                    testing={nodeTest.testing}
                    testingNodes={nodeTest.testingNodes}
                    progress={nodeTest.progress}
                    error={nodeTest.error}
                    onSelectNode={(groupName, nextNode) => saveAppConfig(
                      {
                        source: "builtin",
                        policy: config.policy,
                        nodes: { ...config.profile!.nodes, [groupName]: nextNode },
                      },
                      nextNode ? `已切换 ${groupName} 节点` : `${groupName} 已设为自动换节点`,
                    )}
                    onTestAll={() => void nodeTest.testNodes()}
                    onTestGroup={groupName => void nodeTest.testNodes({ group: groupName })}
                    onStopTest={nodeTest.stopTest}
                  />
                </>
              ) : (
                <Button size="sm" variant="primary" disabled={busy} onClick={openAdvanced}>
                  导入内置代理配置
                </Button>
              )}
            </div>
          )}
        </section>
      )}

      {error && <p className="hg-player-proxy-error" role="alert">{error}</p>}
      {!error && notice && <p className="hg-player-proxy-notice" role="status">{notice}</p>}

      <div className="hg-player-proxy-actions">
        <Button size="sm" disabled={busy} onClick={openAdvanced}>
          完整代理设置
        </Button>
        {onRetry && (
          <Button size="sm" variant="primary" disabled={busy} onClick={onRetry}>
            重新加载播放
          </Button>
        )}
      </div>

      {advancedOpen && (
        <ProxyDialog
          forcedTheme={forcedTheme}
          initialTarget={plugin?.endpoint?.url}
          onClose={() => {
            setAdvancedOpen(false);
            if (config) setSourceDraft(config.source);
          }}
          onSaved={saved => {
            setConfig(saved);
            setSourceDraft(saved.source);
            setCustomUrl(saved.url);
            setError("");
            setNotice("代理设置已保存");
            setAdvancedOpen(false);
          }}
        />
      )}
    </div>
  );
}

export function PluginProxyDialog({ pluginId, onClose }: {
  pluginId: string;
  onClose: () => void;
}) {
  const { theme } = useGlassPreferences();
  const titleId = useId();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const close = () => {
    dialogRef.current?.close();
    closeRef.current();
  };

  useEffect(() => {
    const dialog = dialogRef.current!;
    dialog.showModal();
    const unregister = registerBackHandler(() => {
      close();
      return true;
    }, 20);
    return () => {
      unregister();
      dialog.close();
    };
  }, []);

  return (
    <dialog
      ref={dialogRef}
      className="hg-settings-dialog hg-plugin-proxy-dialog"
      aria-labelledby={titleId}
      onCancel={event => {
        if (event.target !== event.currentTarget) return;
        event.preventDefault();
        close();
      }}
      onClick={event => {
        if (event.target === event.currentTarget) close();
      }}
    >
      <GlassCard
        as="div"
        blur={12}
        tint={theme === "dark" ? 0.8 : 0.9}
        optics={FREETV_DIALOG_OPTICS}
        className="hg-dialog-glass-frame hg-plugin-proxy-frame"
      >
        <header className="hg-plugin-proxy-header">
          <h2 id={titleId}>代理设置</h2>
          <IconButton aria-label="关闭代理设置" onClick={close}><IClose size={18}/></IconButton>
        </header>
        <div className="hg-dialog-scroll hg-plugin-proxy-body">
          <PlayerProxyPanel pluginId={pluginId} surface="dialog"/>
        </div>
      </GlassCard>
    </dialog>
  );
}
