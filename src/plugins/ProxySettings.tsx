import { useEffect, useRef, useState } from "react";
import { Toggle } from "../components/ui";
import { IChevR, IClose, ILink } from "../icons";
import { pluginCommand, pluginError, type ProxyConfig, type ProxySource } from "./client";
import { useHost } from "./HostContext";
import { registerBackHandler } from "../back";

type Probe = { ok: boolean; ms: number; status?: number; error?: string };
const labels: Record<ProxySource, string> = { system: "跟随系统", custom: "自定义" };

export default function ProxySettings() {
  const [saved, setSaved] = useState<ProxyConfig | null>(null), [open, setOpen] = useState(false);
  useEffect(() => { let live = true; void pluginCommand<ProxyConfig>("proxy.get").then(v => { if(live)setSaved(v); }).catch(()=>{}); return()=>{live=false;}; }, []);
  const summary = saved ? `${saved.enabled ? "默认开启" : "默认关闭"} · ${labels[saved.source]}` : "设置应用使用的代理";
  return <><button className="hg-proxy-setting" onClick={()=>setOpen(true)} aria-haspopup="dialog"><span className="hg-proxy-icon"><ILink size={17}/></span><span><b>代理访问</b><small>{summary}</small></span><IChevR size={16}/></button>
    {open&&<ProxyDialog onClose={()=>setOpen(false)} onSaved={v=>{setSaved(v);setOpen(false);}}/>}</>;
}

function ProxyDialog({ onClose, onSaved }: { onClose: () => void; onSaved: (v: ProxyConfig) => void }) {
  const { sources } = useHost(), ref = useRef<HTMLDialogElement>(null), pending = useRef(false);
  const [draft, setDraft] = useState<ProxyConfig | null>(null);
  const [busy, setBusy] = useState<"" | "test" | "save">(""), [error, setError] = useState("");
  const [probe, setProbe] = useState<Probe | null>(null), [visible, setVisible] = useState(false);
  const targets = sources.flatMap(p => p.endpoint ? [{ id: p.meta.id, name: p.meta.name, url: p.endpoint.url }] : []);
  const [target, setTarget] = useState(targets[0]?.url || "");
  const close = () => { if(!pending.current)onClose(); };
  const load = async () => {
    try { setDraft(await pluginCommand<ProxyConfig>("proxy.get")); setError(""); }
    catch (e) { setError(pluginError(e)); }
  };
  useEffect(() => { ref.current!.showModal(); void load(); const un = registerBackHandler(()=>{close();return true;}); return()=>{un();}; }, []);
  const edit = (fields: Partial<ProxyConfig>) => {
    setDraft(current => current && { ...current, ...fields });
    setProbe(null);
    setError("");
  };
  const run = async (action: "test" | "save") => {
    if (!draft || pending.current) return;
    pending.current = true;
    setBusy(action);
    setError("");
    setProbe(null);
    const config = { ...draft, url: draft.source === "custom" ? draft.url : "" };
    try {
      if (action === "test") setProbe(await pluginCommand<Probe>("proxy.test", { ...config, target }));
      else onSaved(await pluginCommand<ProxyConfig>("proxy.set", config));
    } catch(e){setError(pluginError(e));} finally {pending.current=false;setBusy("");}
  };
  const disabled = !draft || !!busy;
  return <dialog className="hg-settings-dialog hg-proxy-dialog" ref={ref} aria-labelledby="proxy-title" onCancel={e=>{e.preventDefault();close();}} onClick={e=>{if(e.target===e.currentTarget)close();}}>
    <header><h2 id="proxy-title"><ILink size={20}/>代理访问</h2><button aria-label="关闭代理设置" disabled={!!busy} onClick={close}><IClose size={20}/></button></header>
    <div className="hg-proxy-modes" role="group" aria-label="默认代理">
      {(["system", "custom"] as const).map(source => <button key={source} disabled={disabled} aria-pressed={draft?.source === source} onClick={() => edit({ source })}>{labels[source]}</button>)}
    </div>
    {draft?.source === "custom" && <>
      <label data-tv-fill-private>代理地址<input aria-label="代理地址" type={visible?"text":"password"} autoComplete="off" spellCheck={false} placeholder="http://127.0.0.1:7890" value={draft.url} disabled={disabled} onChange={e => edit({ url: e.target.value })}/></label>
      <button className="hg-proxy-reveal" disabled={disabled} onClick={() => setVisible(v => !v)}>{visible ? "隐藏地址" : "显示地址"}</button>
      <p>支持 HTTP、HTTPS、SOCKS。使用电脑上的代理时，请填写电脑的局域网地址。</p>
    </>}
    <div className="hg-proxy-default"><span>默认使用代理</span><Toggle label="默认使用代理" on={draft?.enabled === true} disabled={disabled} onChange={enabled => edit({ enabled })}/></div>
    <label>测试地址<input aria-label="测试地址" list="proxy-test-targets" type="url" placeholder="https://你的片源地址" value={target} disabled={disabled} onChange={e=>{setTarget(e.target.value);setProbe(null);}}/></label>
    <datalist id="proxy-test-targets">{targets.map(p => <option key={p.id} value={p.url}>{p.name}</option>)}</datalist>
    {error&&<p role="alert" className="hg-proxy-error">{error}{!draft&&<button onClick={()=>void load()}>重新读取</button>}</p>}
    <p role="status">{busy === "test" ? "正在测试连接…" : probe ? `${probe.ok ? "连接正常" : probe.error || "连接失败"} · ${probe.ms} ms` : `测试使用当前设置${draft?.enabled ? "（默认代理）" : "（直连）"}。`}</p>
    <footer><button disabled={disabled||!target.trim()} onClick={()=>void run("test")}>测试连接</button><button className="hg-watch-action" disabled={disabled} onClick={()=>void run("save")}>{busy==="save"?"保存中…":"保存代理"}</button></footer>
  </dialog>;
}
