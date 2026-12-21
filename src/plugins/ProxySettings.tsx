import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button, GlassNativeSelect, IconButton, SegmentedControl, Toggle } from "../components/ui";
import LoadingStatus, { LoadingSpinner } from "../components/LoadingStatus";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { ICheck, IChevR, IClose, IFileText, ILink, IPlus, IRefresh } from "../icons";
import { registerBackHandler } from "../back";
import { pluginCommand, pluginError, type ProxyConfig, type ProxyDraft, type ProxyPolicy, type ProxyProfile, type ProxySource } from "./client";
import { useHost } from "./HostContext";
import { ProxyNodeGroups, useProxyNodeTest } from "./ProxyNodeGroups";
import { Setting } from "./Setting";

type Probe = { ok: boolean; ms: number; error?: string; route?: ProxySource | "direct" };
type EditableProfile = { id: string; draftId?: string; profile: ProxyProfile };
type Editor =
  | { kind: "add" | "edit"; url: string }
  | { kind: "rename"; name: string }
  | { kind: "delete" };
type Work = "load" | "test" | "save" | "file" | "subscription" | "edit" | "refresh";

const MAX_PROFILES = 32;
const MAX_PROFILE_NAME_CHARS = 80;

export const PROXY_SOURCE_LABELS: Record<ProxySource, string> = { system: "跟随系统", custom: "自定义", builtin: "内置代理" };
export const PROXY_SOURCES: ProxySource[] = ["system", "custom", "builtin"];
export const PROXY_POLICY_LABELS: Record<ProxyPolicy, string> = { direct: "直连", proxy: "使用代理", auto: "自动" };
const labels = PROXY_SOURCE_LABELS;
const proxySources = PROXY_SOURCES;
const policies = PROXY_POLICY_LABELS;
const progress: Record<Work, string> = {
  load: "正在读取代理设置…",
  test: "正在测试连接…",
  save: "正在保存…",
  file: "正在读取文件…",
  subscription: "正在读取订阅…",
  edit: "正在读取订阅地址…",
  refresh: "正在更新订阅…",
};
const updateTime = new Intl.DateTimeFormat("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });

export function isProxyPolicy(value: string): value is ProxyPolicy {
  return value === "direct" || value === "proxy" || value === "auto";
}
const isPolicy = isProxyPolicy;

export default function ProxySettings() {
  const [saved, setSaved] = useState<ProxyConfig | null>(null);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    let active = true;
    const refresh = () => {
      void pluginCommand<ProxyConfig>("proxy.get").then(value => { if (active) setSaved(value); }).catch(() => {});
    };
    refresh();
    window.addEventListener("hpp.proxy.changed", refresh);
    return () => {
      active = false;
      window.removeEventListener("hpp.proxy.changed", refresh);
    };
  }, []);

  const summary = saved
    ? saved.source === "builtin" && saved.profile
      ? `${policies[saved.policy]} · ${labels[saved.source]} · ${saved.profile.name}`
      : `${policies[saved.policy]} · ${labels[saved.source]}`
    : "设置应用使用的代理";
  return <>
    <button type="button" className="settings-entry" onClick={() => setOpen(true)} aria-haspopup="dialog">
      <Setting icon={<ILink size={16}/>} title="代理访问" description={summary}><IChevR size={16}/></Setting>
    </button>
    {open && <ProxyDialog onClose={() => setOpen(false)} onSaved={setSaved}/>}
  </>;
}

export function ProxyDialog({ onClose, onSaved, forcedTheme, initialTarget }: {
  onClose: () => void;
  onSaved: (value: ProxyConfig) => void;
  forcedTheme?: "dark" | "light";
  initialTarget?: string;
}) {
  const { theme: appTheme } = useGlassPreferences();
  const theme = forcedTheme ?? appTheme;
  const fieldId = useId();
  const { sources } = useHost();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const pending = useRef<Work | null>(null);
  const mounted = useRef(true);
  const editorTrigger = useRef<HTMLButtonElement>(null);
  const [draft, setDraft] = useState<ProxyConfig | null>(null);
  const [items, setItems] = useState<EditableProfile[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [initialProfileCount, setInitialProfileCount] = useState(0);
  const [profilesChanged, setProfilesChanged] = useState(false);
  const [busy, setBusy] = useState<Work | null>("load");
  const [error, setError] = useState("");
  const [probe, setProbe] = useState<Probe | null>(null);
  const [editor, setEditor] = useState<Editor | null>(null);
  const targets = sources.flatMap(source => source.endpoint ? [{ id: source.meta.id, name: source.meta.name, url: source.endpoint.url }] : []);
  const [target, setTarget] = useState(initialTarget || targets[0]?.url || "");

  const activeItem = items.find(item => item.id === selectedId) ?? items[0] ?? null;
  const profile = activeItem?.profile ?? null;
  const activeDraftId = activeItem?.draftId;
  const activeProfileId = activeItem?.id;
  const removingAll = initialProfileCount > 0 && items.length === 0;

  const close = () => {
    dialogRef.current?.close();
    onClose();
  };
  const dismissEditor = () => {
    setEditor(null);
    setError("");
  };
  const back = () => {
    if (pending.current === "save") return;
    if (editor && pending.current === null) dismissEditor();
    else close();
  };
  const run = async (action: Work, work: () => Promise<void>) => {
    if (pending.current !== null) return;
    pending.current = action;
    setBusy(action);
    setError("");
    setProbe(null);
    try {
      await work();
    } catch (failure) {
      if (mounted.current) setError(pluginError(failure));
    } finally {
      pending.current = null;
      if (mounted.current) setBusy(null);
    }
  };
  const load = () => run("load", async () => {
    const value = await pluginCommand<ProxyConfig>("proxy.get");
    if (!mounted.current) return;
    const list = value.profiles?.length ? value.profiles : (value.profile ? [value.profile] : []);
    setDraft(value);
    setItems(list.map(entry => ({ id: entry.id, profile: entry })));
    setSelectedId(value.activeProfileId ?? list[0]?.id ?? null);
    setInitialProfileCount(list.length);
    setProfilesChanged(false);
  });
  useEffect(() => {
    mounted.current = true;
    const dialog = dialogRef.current!;
    dialog.showModal();
    void load();
    return () => {
      mounted.current = false;
      dialog.close();
    };
  }, []);
  useEffect(() => registerBackHandler(() => { back(); return true; }, 30), [editor, onClose]);
  useLayoutEffect(() => {
    if (!editor) {
      editorTrigger.current?.focus();
      editorTrigger.current = null;
    }
  }, [editor]);

  const nodeTest = useProxyNodeTest({
    profile: draft?.source === "builtin" ? profile : null,
    draftId: activeDraftId,
    profileId: activeDraftId ? undefined : activeProfileId,
  });

  const edit = (fields: Partial<ProxyConfig>) => {
    setDraft(current => current && { ...current, ...fields });
    setProbe(null);
    setError("");
  };
  const updateActiveProfile = (updater: (current: ProxyProfile) => ProxyProfile) => {
    if (!activeItem) return;
    const targetId = activeItem.id;
    setItems(current => current.map(item => (
      item.id === targetId ? { ...item, profile: updater(item.profile) } : item
    )));
    setProfilesChanged(true);
    setProbe(null);
    setError("");
  };
  const submit = (action: "test" | "save") => {
    if (!draft) return;
    if (action === "save") nodeTest.stopTest();
    return run(action, async () => {
      if (action === "test") {
        const result = await pluginCommand<Probe>("proxy.test", {
          source: draft.source,
          policy: draft.policy,
          url: draft.source === "custom" ? draft.url : "",
          draftId: activeDraftId,
          profileId: activeDraftId ? undefined : activeProfileId,
          removeProfile: removingAll,
          nodes: profile?.nodes,
          target,
        });
        if (mounted.current) setProbe(result);
      } else {
        const saved = await pluginCommand<ProxyConfig>("proxy.set", {
          source: draft.source,
          policy: draft.policy,
          url: draft.source === "custom" ? draft.url : "",
          activeProfileId: activeItem?.id ?? null,
          removeProfile: removingAll,
          multiNodeMedia: Boolean(draft.multiNodeMedia),
          profiles: items.map(item => ({
            id: item.id,
            ...(item.draftId ? { draftId: item.draftId } : {}),
            name: item.profile.name,
            nodes: item.profile.nodes,
          })),
        });
        if (!mounted.current) return;
        onSaved(saved);
        close();
      }
    });
  };
  const prepare = (kind: "file" | "subscription" | "refresh", mode: "add" | "replace", url?: string) => {
    if (mode === "add" && items.length >= MAX_PROFILES) {
      setError(`最多保存 ${MAX_PROFILES} 个内置代理配置`);
      return;
    }
    const targetItem = mode === "replace" ? activeItem : null;
    const targetItemId = targetItem?.id;
    const targetDraftId = targetItem?.draftId;
    const previousNodes = targetItem?.profile.nodes;
    nodeTest.stopTest();
    return run(kind, async () => {
      const result = kind === "file"
        ? await invoke<ProxyDraft | null>("pick_proxy_yaml")
        : await pluginCommand<ProxyDraft>("proxy.prepare", {
          input: kind === "subscription"
            ? { kind, url }
            : { kind, draftId: targetDraftId, profileId: targetDraftId ? undefined : targetItemId },
        });
      if (!result || !mounted.current) return;

      const nextProfile = result.profile;
      if (mode === "replace" && (kind === "refresh" || editor?.kind === "edit")) {
        for (const group of nextProfile.groups) {
          const node = previousNodes?.[group.name];
          if (node && group.nodes.includes(node)) nextProfile.nodes[group.name] = node;
        }
      }
      if (mode === "add" || !targetItemId) {
        const entry: EditableProfile = {
          id: result.draftId,
          draftId: result.draftId,
          profile: { ...nextProfile, id: result.draftId },
        };
        setItems(current => [...current, entry]);
        setSelectedId(result.draftId);
      } else {
        setItems(current => current.map(item => (
          item.id === targetItemId
            ? { id: targetItemId, draftId: result.draftId, profile: { ...nextProfile, id: targetItemId } }
            : item
        )));
      }
      setProfilesChanged(true);
      setEditor(null);
      setProbe(null);
      setError("");
    });
  };
  const modify = () => {
    if (!activeItem) return;
    return run("edit", async () => {
      const url = await pluginCommand<string>("proxy.subscription.get", {
        draftId: activeItem.draftId,
        profileId: activeItem.draftId ? undefined : activeItem.id,
      });
      if (mounted.current) setEditor({ kind: "edit", url });
    });
  };
  const applyRename = (rawName: string) => {
    const name = rawName.trim();
    if (!name) {
      setError("请填写配置名称");
      return;
    }
    if ([...name].length > MAX_PROFILE_NAME_CHARS) {
      setError(`配置名称最多 ${MAX_PROFILE_NAME_CHARS} 个字符`);
      return;
    }
    updateActiveProfile(current => ({ ...current, name }));
    setEditor(null);
  };
  const removeActiveProfile = () => {
    if (!activeItem) return;
    nodeTest.stopTest();
    const index = items.findIndex(item => item.id === activeItem.id);
    const nextItems = items.filter(item => item.id !== activeItem.id);
    const nextSelected = nextItems[index]?.id ?? nextItems[index - 1]?.id ?? nextItems[0]?.id ?? null;
    setItems(nextItems);
    setSelectedId(nextSelected);
    setProfilesChanged(true);
    setEditor(null);
    setProbe(null);
    setError("");
  };

  const disabled = !draft || busy !== null;
  const profileRequired = draft?.source === "builtin" && items.length === 0 && !removingAll;
  const status = busy ? progress[busy] : probe
    ? [probe.ok ? "连接正常" : probe.error || "连接失败", probe.route === "direct" ? "直连" : probe.route && labels[probe.route], `${probe.ms} ms`].filter(Boolean).join(" · ")
    : removingAll
      ? draft?.source === "builtin" ? "保存后移除配置，代理来源切换为跟随系统。" : "保存后移除内置代理配置。"
      : activeItem?.draftId
        ? "配置已读取，保存后生效。"
        : profilesChanged ? "配置已更改，保存后生效。" : "";

  const renderSubscriptionAddForm = () => (
    <form className="hg-proxy-editor" onSubmit={event => {
      event.preventDefault();
      if (editor?.kind === "add" && editor.url.trim()) void prepare("subscription", "add", editor.url.trim());
    }}>
      <div data-tv-fill-private>
        <label htmlFor={`${fieldId}-sub`}>订阅地址</label>
        <GlassInput id={`${fieldId}-sub`} className="w-full" autoFocus type="text" inputMode="url" autoComplete="off" spellCheck={false} placeholder="https://…"
          value={editor?.kind === "add" ? editor.url : ""}
          disabled={disabled} onValueChange={url => setEditor({ kind: "add", url })}/>
      </div>
      <div className="hg-proxy-actions">
        <Button disabled={disabled} onClick={dismissEditor}>取消</Button>
        <Button variant="primary" type="submit" loading={busy === "subscription"} disabled={disabled || editor?.kind !== "add" || !editor.url.trim()}>
          导入
        </Button>
      </div>
    </form>
  );

  return <dialog className="hg-settings-dialog hg-proxy-dialog" data-theme={forcedTheme} ref={dialogRef} aria-labelledby="proxy-title"
    onCancel={event => { event.preventDefault(); event.stopPropagation(); back(); }} onClick={event => { if (event.target === event.currentTarget) back(); }}>
    <GlassCard as="div" blur={12} tint={theme === "dark" ? 0.8 : 0.9} optics={FREETV_DIALOG_OPTICS} className="hg-dialog-glass-frame hg-proxy-frame">
    <header>
      <h2 id="proxy-title">代理访问</h2>
      <IconButton aria-label="关闭代理设置" disabled={busy === "save"} onClick={close}><IClose size={18}/></IconButton>
    </header>
    <div className="hg-proxy-body">
      {!draft && busy === "load" && <div className="hg-proxy-loading-state"><LoadingStatus>正在读取代理设置…</LoadingStatus></div>}
      {draft && <>
        <SegmentedControl className="hg-proxy-modes" label="代理来源" disabled={disabled} value={draft.source}
          options={proxySources.filter(source => source !== "builtin" || draft.builtinAvailable).map(source => ({ value: source, label: labels[source] }))}
          onChange={source => {
            if (source !== "builtin") nodeTest.stopTest();
            setEditor(null);
            edit({ source });
          }}/>
        <label className="hg-proxy-line">
          <span>默认选路</span>
          <GlassNativeSelect aria-label="默认选路" value={draft.policy} disabled={disabled} onChange={event => {
            const policy = event.target.value;
            if (isPolicy(policy)) edit({ policy });
          }}>
            {Object.entries(policies).map(([value, label]) => <option value={value} key={value}>{label}</option>)}
          </GlassNativeSelect>
        </label>

        {draft.source === "custom" && <div className="hg-proxy-address">
          <label htmlFor={`${fieldId}-custom`}>代理地址</label>
          <GlassInput id={`${fieldId}-custom`} className="w-full" type="text" autoComplete="off" spellCheck={false} placeholder="http://127.0.0.1:7890"
            value={draft.url} disabled={disabled} onValueChange={url => edit({ url })}/>
          <p>支持 HTTP、HTTPS、SOCKS。代理运行在另一台设备上时，请填写它的局域网地址。</p>
        </div>}

        {draft.source === "builtin" && <>
          {items.length === 0 || !activeItem || !profile ? (
            <section className="hg-proxy-profile" aria-label="内置代理配置">
              <div className="hg-proxy-profile-heading">
                <span className="hg-proxy-profile-icon"><IFileText size={22}/></span>
                <div>
                  <h3>添加代理配置</h3>
                  <p>使用 HTTPS 订阅或导入本地配置文件。</p>
                </div>
              </div>
              <div className="hg-proxy-actions" hidden={editor !== null}>
                <Button variant="primary" disabled={disabled || editor !== null} onClick={event => {
                  editorTrigger.current = event.currentTarget;
                  setError("");
                  setEditor({ kind: "add", url: "" });
                }}><IPlus size={15}/>添加订阅</Button>
                <Button loading={busy === "file"} disabled={disabled || editor !== null} onClick={() => void prepare("file", "add")}>
                  导入文件
                </Button>
              </div>
              {editor?.kind === "add" && renderSubscriptionAddForm()}
            </section>
          ) : <>
            <section className="hg-proxy-profiles" aria-label="代理配置列表">
              <div className="hg-proxy-profiles-head">
                <h3>代理配置</h3>
                <div className="hg-proxy-profiles-add">
                  <Button size="sm" disabled={disabled || editor !== null || items.length >= MAX_PROFILES} onClick={event => {
                    editorTrigger.current = event.currentTarget;
                    setError("");
                    setEditor({ kind: "add", url: "" });
                  }}><IPlus size={14}/>添加订阅</Button>
                  <Button size="sm" loading={busy === "file"} disabled={disabled || editor !== null || items.length >= MAX_PROFILES} onClick={() => void prepare("file", "add")}>
                    导入文件
                  </Button>
                </div>
              </div>
              {editor?.kind === "add" && <div className="hg-proxy-profile">{renderSubscriptionAddForm()}</div>}
              <div className="hg-proxy-profile-list" role="radiogroup" aria-label="内置代理配置列表">
                {items.map(item => {
                  const isSelected = item.id === activeItem.id;
                  const meta = item.draftId
                    ? "待保存"
                    : item.profile.subscription
                      ? item.profile.updatedAt ? updateTime.format(item.profile.updatedAt) : "订阅"
                      : "本地";
                  return (
                    <button
                      key={item.id}
                      type="button"
                      role="radio"
                      aria-checked={isSelected}
                      data-selected={isSelected ? "true" : undefined}
                      className="hg-proxy-profile-option"
                      disabled={disabled || editor !== null}
                      onClick={() => {
                        if (isSelected) return;
                        nodeTest.stopTest();
                        setSelectedId(item.id);
                        setProfilesChanged(true);
                        setProbe(null);
                        setError("");
                      }}
                    >
                      <span className="hg-proxy-profile-option-name">
                        {isSelected ? <ICheck size={14}/> : (item.profile.subscription ? <ILink size={14}/> : <IFileText size={14}/>)}
                        <span>{item.profile.name}</span>
                      </span>
                      <span className="hg-proxy-profile-option-meta">{meta}</span>
                    </button>
                  );
                })}
              </div>
            </section>

            <section className="hg-proxy-profile" aria-label="内置代理配置">
              <div className="hg-proxy-profile-heading">
                <span className="hg-proxy-profile-icon">{profile.subscription ? <ILink size={22}/> : <IFileText size={22}/>}</span>
                <div>
                  <h3>{profile.name}</h3>
                  <p>{profile.subscription
                    ? `HTTPS 订阅${profile.updatedAt ? ` · ${updateTime.format(profile.updatedAt)} 更新` : ""}`
                    : "本地文件"}</p>
                </div>
              </div>
              <div className="hg-proxy-actions" hidden={editor !== null}>
                {profile.subscription && <>
                  <Button loading={busy === "edit"} disabled={disabled || editor !== null} onClick={event => {
                    editorTrigger.current = event.currentTarget;
                    void modify();
                  }}>修改订阅</Button>
                  <Button loading={busy === "refresh"} disabled={disabled || editor !== null} onClick={() => void prepare("refresh", "replace")}>{busy !== "refresh" && <IRefresh size={15}/>}更新订阅</Button>
                </>}
                <Button loading={busy === "file"} disabled={disabled || editor !== null} onClick={() => void prepare("file", "replace")}>
                  替换文件
                </Button>
                <Button disabled={disabled || editor !== null} onClick={event => {
                  editorTrigger.current = event.currentTarget;
                  setError("");
                  setEditor({ kind: "rename", name: profile.name });
                }}>重命名</Button>
                <Button className="hg-proxy-danger" disabled={disabled || editor !== null} onClick={event => {
                  editorTrigger.current = event.currentTarget;
                  setError("");
                  setEditor({ kind: "delete" });
                }}>{profile.subscription ? "删除订阅" : "移除配置"}</Button>
              </div>
              {editor?.kind === "delete" ? <div className="hg-proxy-editor">
                <p>{items.length === 1
                  ? `${profile.subscription ? "删除这条订阅及其节点？" : "移除这份代理配置？"}保存后，代理来源将切换为跟随系统。`
                  : `删除「${profile.name}」？保存后将切换到其他配置。`}</p>
                <div className="hg-proxy-actions">
                  <Button autoFocus onClick={dismissEditor}>取消</Button>
                  <Button className="hg-proxy-danger" onClick={removeActiveProfile}>{profile.subscription ? "删除" : "移除"}</Button>
                </div>
              </div> : editor?.kind === "rename" ? <form className="hg-proxy-editor" onSubmit={event => {
                event.preventDefault();
                applyRename(editor.name);
              }}>
                <div>
                  <label htmlFor={`${fieldId}-name`}>配置名称</label>
                  <GlassInput id={`${fieldId}-name`} className="w-full" autoFocus type="text" autoComplete="off" spellCheck={false} maxLength={MAX_PROFILE_NAME_CHARS}
                    value={editor.name} disabled={disabled} onValueChange={name => setEditor({ kind: "rename", name })}/>
                </div>
                <div className="hg-proxy-actions">
                  <Button disabled={disabled} onClick={dismissEditor}>取消</Button>
                  <Button variant="primary" type="submit" disabled={disabled || !editor.name.trim()}>确定</Button>
                </div>
              </form> : editor?.kind === "edit" && <form className="hg-proxy-editor" onSubmit={event => {
                event.preventDefault();
                if (editor.url.trim()) void prepare("subscription", "replace", editor.url.trim());
              }}>
                <div data-tv-fill-private>
                  <label htmlFor={`${fieldId}-sub`}>订阅地址</label>
                  <GlassInput id={`${fieldId}-sub`} className="w-full" autoFocus type="text" inputMode="url" autoComplete="off" spellCheck={false} placeholder="https://…" value={editor.url}
                    disabled={disabled} onValueChange={url => setEditor({ ...editor, url })}/>
                </div>
                <div className="hg-proxy-actions">
                  <Button disabled={disabled} onClick={dismissEditor}>取消</Button>
                  <Button variant="primary" type="submit" loading={busy === "subscription"} disabled={disabled || !editor.url.trim()}>
                    保存
                  </Button>
                </div>
              </form>}
            </section>

            {!!profile.groups.length && (
              <ProxyNodeGroups
                profile={profile}
                disabled={disabled || editor !== null}
                forcedTheme={forcedTheme}
                results={nodeTest.results}
                testing={nodeTest.testing}
                testingNodes={nodeTest.testingNodes}
                progress={nodeTest.progress}
                error={nodeTest.error}
                onSelectNode={(groupName, nodeName) => updateActiveProfile(current => ({
                  ...current,
                  nodes: { ...current.nodes, [groupName]: nodeName },
                }))}
                onTestAll={() => void nodeTest.testNodes()}
                onTestGroup={groupName => void nodeTest.testNodes({ group: groupName })}
                onStopTest={nodeTest.stopTest}
              />
            )}

            <details className="hg-proxy-advanced">
              <summary>高级选项</summary>
              <div className="hg-proxy-line hg-proxy-toggle-line">
                <span>多节点并发分片</span>
                <Toggle on={Boolean(draft.multiNodeMedia)} disabled={disabled} label="多节点并发分片" onChange={multiNodeMedia => edit({ multiNodeMedia })}/>
              </div>
              <p className="hg-proxy-advanced-note">仅对媒体分片与 Range 下载生效；绑定出口 IP 的源会自动回退单节点。</p>
            </details>
          </>}
        </>}

        <div className="hg-proxy-test-address">
          <label htmlFor={`${fieldId}-test`}>测试地址</label>
          <GlassInput id={`${fieldId}-test`} className="w-full" list="proxy-test-targets" type="url" placeholder="https://你的片源地址" value={target} disabled={disabled}
            onValueChange={next => { setTarget(next); setProbe(null); }}/>
        </div>
        <datalist id="proxy-test-targets">{targets.map(source => <option key={source.id} value={source.url}>{source.name}</option>)}</datalist>
      </>}
    </div>
    <footer>
      {error && <div className="hg-proxy-error" role="alert">{error}{!draft && <Button loading={busy === "load"} onClick={() => void load()}>重试</Button>}</div>}
      <p className="hg-proxy-status" role="status" data-result={probe ? probe.ok ? "success" : "error" : undefined}>{busy ? <><LoadingSpinner size={14}/><span>{status}</span></> : status}</p>
      <div className="hg-proxy-footer-actions">
        <Button loading={busy === "test"} disabled={disabled || profileRequired || !target.trim() || editor !== null} onClick={() => void submit("test")}>测试连接</Button>
        <Button variant="primary" loading={busy === "save"} disabled={disabled || profileRequired || editor !== null} onClick={() => void submit("save")}>保存</Button>
      </div>
    </footer>
    </GlassCard>
  </dialog>;
}
