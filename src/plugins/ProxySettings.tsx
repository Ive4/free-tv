import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button, GlassNativeSelect, IconButton, SegmentedControl } from "../components/ui";
import LoadingStatus, { LoadingSpinner } from "../components/LoadingStatus";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { IChevR, IClose, IFileText, ILink, IPlus, IRefresh } from "../icons";
import { registerBackHandler } from "../back";
import { pluginCommand, pluginError, type ProxyConfig, type ProxyDraft, type ProxyPolicy, type ProxySource } from "./client";
import { useHost } from "./HostContext";
import { ProxyNodeGroups, useProxyNodeTest } from "./ProxyNodeGroups";
import { Setting } from "./Setting";

type Probe = { ok: boolean; ms: number; error?: string; route?: ProxySource | "direct" };
type ProfileChange = { kind: "replace"; draftId: string } | { kind: "remove" };
type Editor = { kind: "add" | "edit"; url: string } | { kind: "delete" };
type Work = "load" | "test" | "save" | "file" | "subscription" | "edit" | "refresh";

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
    void pluginCommand<ProxyConfig>("proxy.get").then(value => { if (active) setSaved(value); }).catch(() => {});
    return () => { active = false; };
  }, []);

  const summary = saved ? `${policies[saved.policy]} · ${labels[saved.source]}` : "设置应用使用的代理";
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
  const [busy, setBusy] = useState<Work | null>("load");
  const [error, setError] = useState("");
  const [probe, setProbe] = useState<Probe | null>(null);
  const [change, setChange] = useState<ProfileChange | null>(null);
  const [editor, setEditor] = useState<Editor | null>(null);
  const targets = sources.flatMap(source => source.endpoint ? [{ id: source.meta.id, name: source.meta.name, url: source.endpoint.url }] : []);
  const [target, setTarget] = useState(initialTarget || targets[0]?.url || "");
  const draftId = change?.kind === "replace" ? change.draftId : undefined;
  const removing = change?.kind === "remove";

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
    if (mounted.current) setDraft(value);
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

  const profile = draft?.profile ?? null;
  const nodeTest = useProxyNodeTest({
    profile: draft?.source === "builtin" ? profile : null,
    draftId,
  });

  const edit = (fields: Partial<ProxyConfig>) => {
    setDraft(current => current && { ...current, ...fields });
    setProbe(null);
    setError("");
  };
  const submit = (action: "test" | "save") => {
    if (!draft) return;
    if (action === "save") nodeTest.stopTest();
    const config = {
      source: draft.source,
      policy: draft.policy,
      url: draft.source === "custom" ? draft.url : "",
      draftId,
      removeProfile: removing,
      nodes: draft.profile?.nodes,
    };
    return run(action, async () => {
      if (action === "test") {
        const result = await pluginCommand<Probe>("proxy.test", { ...config, target });
        if (mounted.current) setProbe(result);
      } else {
        const saved = await pluginCommand<ProxyConfig>("proxy.set", config);
        if (!mounted.current) return;
        onSaved(saved);
        close();
      }
    });
  };
  const prepare = (kind: "file" | "subscription" | "refresh", url?: string) => {
    nodeTest.stopTest();
    return run(kind, async () => {
    const result = kind === "file"
      ? await invoke<ProxyDraft | null>("pick_proxy_yaml")
      : await pluginCommand<ProxyDraft>("proxy.prepare", {
        input: kind === "subscription" ? { kind, url } : { kind, draftId },
      });
    if (!result || !mounted.current) return;

    const profile = result.profile;
    if (kind === "refresh" || editor?.kind === "edit") {
      const previousNodes = draft?.profile?.nodes;
      for (const group of profile.groups) {
        const node = previousNodes?.[group.name];
        if (node && group.nodes.includes(node)) profile.nodes[group.name] = node;
      }
    }
    setChange({ kind: "replace", draftId: result.draftId });
    setEditor(null);
    edit({ profile });
  });
  };
  const modify = () => run("edit", async () => {
    const url = await pluginCommand<string>("proxy.subscription.get", { draftId });
    if (mounted.current) setEditor({ kind: "edit", url });
  });

  const disabled = !draft || busy !== null;
  const profileRequired = draft?.source === "builtin" && !profile && !removing;
  const status = busy ? progress[busy] : probe
    ? [probe.ok ? "连接正常" : probe.error || "连接失败", probe.route === "direct" ? "直连" : probe.route && labels[probe.route], `${probe.ms} ms`].filter(Boolean).join(" · ")
    : removing
      ? draft?.source === "builtin" ? "保存后移除配置，代理来源切换为跟随系统。" : "保存后移除内置代理配置。"
      : change ? "配置已读取，保存后生效。" : "";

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
          <section className="hg-proxy-profile" aria-label="内置代理配置">
            <div className="hg-proxy-profile-heading">
              <span className="hg-proxy-profile-icon">{profile?.subscription ? <ILink size={22}/> : <IFileText size={22}/>}</span>
              <div>
                <h3>{profile?.name ?? "添加代理配置"}</h3>
                <p>{profile?.subscription
                  ? `HTTPS 订阅${profile.updatedAt ? ` · ${updateTime.format(profile.updatedAt)} 更新` : ""}`
                  : profile ? "本地文件" : "使用 HTTPS 订阅或导入本地配置文件。"}</p>
              </div>
            </div>
            <div className="hg-proxy-actions" hidden={editor !== null}>
              {profile?.subscription ? <>
                <Button loading={busy === "edit"} disabled={disabled || editor !== null} onClick={event => {
                  editorTrigger.current = event.currentTarget;
                  void modify();
                }}>修改订阅</Button>
                <Button loading={busy === "refresh"} disabled={disabled || editor !== null} onClick={() => void prepare("refresh")}>{busy !== "refresh" && <IRefresh size={15}/>}更新订阅</Button>
              </> : <Button variant="primary" disabled={disabled || editor !== null} onClick={event => {
                editorTrigger.current = event.currentTarget;
                setError("");
                setEditor({ kind: "add", url: "" });
              }}><IPlus size={15}/>添加订阅</Button>}
              <Button loading={busy === "file"} disabled={disabled || editor !== null} onClick={() => void prepare("file")}>
                {profile ? "替换文件" : "导入文件"}
              </Button>
              {profile && <Button className="hg-proxy-danger" disabled={disabled || editor !== null} onClick={event => {
                editorTrigger.current = event.currentTarget;
                setError("");
                setEditor({ kind: "delete" });
              }}>{profile.subscription ? "删除订阅" : "移除配置"}</Button>}
            </div>
            {editor?.kind === "delete" ? <div className="hg-proxy-editor">
              <p>{profile?.subscription ? "删除这条订阅及其节点？" : "移除这份代理配置？"}保存后，代理来源将切换为跟随系统。</p>
              <div className="hg-proxy-actions">
                <Button autoFocus onClick={dismissEditor}>取消</Button>
                <Button className="hg-proxy-danger" onClick={() => {
                  nodeTest.stopTest();
                  setEditor(null);
                  setChange({ kind: "remove" });
                  edit({ profile: null });
                }}>{profile?.subscription ? "删除" : "移除"}</Button>
              </div>
            </div> : editor && <form className="hg-proxy-editor" onSubmit={event => {
              event.preventDefault();
              if (editor.url.trim()) void prepare("subscription", editor.url.trim());
            }}>
              <div data-tv-fill-private>
                <label htmlFor={`${fieldId}-sub`}>订阅地址</label>
                <GlassInput id={`${fieldId}-sub`} className="w-full" autoFocus type="text" inputMode="url" autoComplete="off" spellCheck={false} placeholder="https://…" value={editor.url}
                  disabled={disabled} onValueChange={url => setEditor({ ...editor, url })}/>
              </div>
              <div className="hg-proxy-actions">
                <Button disabled={disabled} onClick={dismissEditor}>取消</Button>
                <Button variant="primary" type="submit" loading={busy === "subscription"} disabled={disabled || !editor.url.trim()}>
                  {editor.kind === "edit" ? "保存" : "导入"}
                </Button>
              </div>
            </form>}
          </section>

          {!!profile?.groups.length && (
            <ProxyNodeGroups
              profile={profile}
              disabled={disabled || editor !== null}
              forcedTheme={forcedTheme}
              results={nodeTest.results}
              testing={nodeTest.testing}
              testingNodes={nodeTest.testingNodes}
              progress={nodeTest.progress}
              error={nodeTest.error}
              onSelectNode={(groupName, nodeName) => edit({
                profile: { ...profile, nodes: { ...profile.nodes, [groupName]: nodeName } },
              })}
              onTestAll={() => void nodeTest.testNodes()}
              onTestGroup={groupName => void nodeTest.testNodes({ group: groupName })}
              onStopTest={nodeTest.stopTest}
            />
          )}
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
