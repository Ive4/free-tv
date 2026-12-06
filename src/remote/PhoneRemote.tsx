import { invoke } from "@tauri-apps/api/core";
import { useEffect, useId, useRef, useState } from "react";
import { registerBackHandler } from "../back";
import { Button, IconButton, Modal, Panel, Toggle } from "../components/ui";
import { IBack, IChevronDown, IDownload, IFileText, ILink, IMic, IMore, IQrScan, IRefresh, ISettings, ISparkF, ITelevision } from "../icons";
import { BrowseFrame, Notice } from "../plugins/BrowsePages";
import { pluginCommand, type InstalledPlugin } from "../plugins/client";
import { parseRemoteIntent } from "./intent";
import type { TvAction } from "./tvActions";
import { mountRemote } from "./web.js";
import "./phone-remote.css";

type SavedTv = { id: string; name: string; remark: string; online: boolean; connected: boolean; lastConnected: number; needsApproval: boolean };
type Nearby = { id: string; name: string };
type Paired = { kind: "connected"; id: string; name: string };
type Waiting = { kind: "waiting"; name: string; comparison: string };
type Occupied = { kind: "occupied"; name: string; takeover: string };
type PairReply = Waiting | Paired | Occupied | { kind: "idle" | "denied" | "blocked" | "expired" };
type Devices = { saved: SavedTv[]; nearby: Nearby[]; smart: boolean; voiceEnabled: boolean; error: string | null; pending: PairReply };
type Assets = { html: string; css: string; smartCommands: boolean; speechEnabled: boolean };
type VoiceStatus = { status: "ready" | "unavailable" };
type VoiceMode = "hold" | "auto";
type VoiceProgress = { text: string; endpoint: boolean };
type VoiceModelProgress =
  | { state: "idle" | "preparing" }
  | { state: "downloading"; percent: number }
  | { state: "failed"; message: string };

const isInstallingModel = (model: VoiceModelProgress | undefined) =>
  model?.state === "downloading" || model?.state === "preparing";

type PhoneCommand =
  | { kind: "list"; refresh: boolean }
  | { kind: "request" | "connect"; id: string }
  | { kind: "scan"; link: string }
  | { kind: "takeover"; takeover: string }
  | { kind: "rename"; id: string; remark: string }
  | { kind: "forget"; id: string; localOnly: boolean }
  | { kind: "smart" | "voicePreference"; enabled: boolean }
  | { kind: "action"; id: number; action: TvAction }
  | { kind: "transferPlugins"; id: number; ids: string[] }
  | { kind: "state"; playback?: string; page?: number }
  | { kind: "pairStatus" | "cancelPair" | "loadPage" | "disconnect" | "scanCamera" | "voiceStatus" | "voiceModelDownload" | "voiceModelProgress" | "voicePrepare" | "voiceListen" | "voiceProgress" | "voiceStop" | "voiceCancel" | "voiceSettings" };

function command<T>(command: PhoneCommand) {
  return invoke<T>("phone_remote", { command });
}

function message(cause: unknown) {
  if (cause && typeof cause === "object" && "message" in cause && typeof cause.message === "string") return cause.message;
  return String(cause || "操作失败，请重试。");
}

const drafts = new Map<string, string>();
const pairMessages = {
  idle: "",
  denied: "电视拒绝了本次配对，可以重新申请。",
  blocked: "电视已永久拒绝这次安装。请在电视的「我的 → 手机遥控」中解除拒绝。",
  expired: "配对申请已失效，请重新申请。",
};

const capabilityEvent = "hghub.remoteCapabilities";

export function PhoneRemotePanel({ openSmart, active }: { openSmart: () => void; active: boolean }) {
  const [devices, setDevices] = useState<Devices>();
  const [waiting, setWaiting] = useState<Waiting>();
  const [connected, setConnected] = useState<Paired>();
  const [occupied, setOccupied] = useState<Occupied>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [link, setLink] = useState("");
  const [showLink, setShowLink] = useState(false);
  const [managing, setManaging] = useState<string>();
  const [editing, setEditing] = useState<{ id: string; remark: string }>();
  const [forgetting, setForgetting] = useState<SavedTv>();
  const [onlyLocal, setOnlyLocal] = useState(false);
  const inProgress = useRef(false);
  const pageId = useId();

  async function reload(refresh = false) {
    setDevices(await command<Devices>({ kind: "list", refresh }));
  }

  async function operate(work: () => Promise<void>) {
    if (inProgress.current) return;
    inProgress.current = true;
    setBusy(true);
    setError("");
    try { await work(); }
    catch (cause) { setError(message(cause)); }
    finally { inProgress.current = false; setBusy(false); }
  }

  async function pairReply(reply: PairReply) {
    if (reply.kind === "connected") {
      setWaiting(undefined);
      setConnected(reply);
    } else if (reply.kind === "waiting") {
      setWaiting(reply);
    } else if (reply.kind === "occupied") {
      setWaiting(undefined);
      setOccupied(reply);
    } else {
      setWaiting(undefined);
      setError(pairMessages[reply.kind]);
      await reload();
    }
  }

  useEffect(() => {
    void operate(async () => {
      const result = await command<Devices>({ kind: "list", refresh: true });
      setDevices(result);
      if (result.pending.kind === "waiting") setWaiting(result.pending);
    });
    const refresh = () => { if (document.visibilityState === "visible") void reload(true).catch(cause => setError(message(cause))); };
    window.addEventListener("online", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      window.removeEventListener("online", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, []);

  useEffect(() => {
    if (connected || waiting || occupied) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible" && !inProgress.current) void reload(true).catch(cause => setError(message(cause)));
    }, 8000);
    return () => clearInterval(timer);
  }, [connected, waiting, occupied]);

  useEffect(() => {
    if (!waiting) return;
    let stopped = false;
    let timer: number;
    async function check() {
      try {
        const result = await command<PairReply>({ kind: "pairStatus" });
        if (stopped) return;
        if (result.kind !== "waiting") {
          await pairReply(result);
          return;
        }
      } catch (cause) { if (!stopped) setError(message(cause)); }
      if (!stopped) timer = window.setTimeout(check, 1000);
    }
    timer = window.setTimeout(check, 750);
    return () => { stopped = true; clearTimeout(timer); };
  }, [waiting]);

  function finishConnection(notice?: string) {
    setConnected(undefined);
    void reload(true).catch(cause => setError(message(cause)));
    if (notice) setError(notice);
  }

  async function closeRemote() {
    try { await command({ kind: "disconnect" }); }
    catch (cause) { finishConnection(message(cause)); return; }
    finishConnection();
  }

  useEffect(() => {
    if (!connected || !active) return;
    return registerBackHandler(() => { void closeRemote(); return true; }, 100);
  }, [connected, active]);

  function cancelTakeover() {
    setOccupied(undefined);
    void reload().catch(cause => setError(message(cause)));
  }

  useEffect(() => {
    if (!occupied || !active) return;
    return registerBackHandler(() => { if (!busy) cancelTakeover(); return true; }, 100);
  }, [occupied, active, busy]);

  async function forget() {
    if (!forgetting) return;
    await operate(async () => {
      try { await command({ kind: "forget", id: forgetting.id, localOnly: onlyLocal }); }
      catch (cause) {
        setOnlyLocal(true);
        throw cause;
      }
      drafts.delete(forgetting.id);
      setForgetting(undefined);
      setOnlyLocal(false);
      await reload();
    });
  }

  if (connected) return <RemoteControl key={connected.id} tv={connected} onBack={() => void closeRemote()} onClose={finishConnection} openSmart={openSmart}/>;
  const hasSaved = !!devices?.saved.length;
  return <section className="hg-my-tvs" aria-label="我的电视">
      {occupied && <Modal open onClose={cancelTakeover}>
        <section className="p-5" role="alertdialog" aria-modal="true" aria-labelledby={pageId + "-takeover"} aria-describedby={pageId + "-takeover-help"}>
          <h2 id={pageId + "-takeover"}>电视已有客户端连接</h2>
          <p id={pageId + "-takeover-help"} className="mt-2 text-mut">要断开目前的客户端，并连接到「{occupied.name}」吗？</p>
          <div className="hg-my-tvs-actions mt-4">
            <Button autoFocus onClick={cancelTakeover}>取消</Button>
            <Button variant="primary" onClick={() => void operate(async () => {
              setOccupied(undefined);
              await pairReply(await command<PairReply>({ kind: "takeover", takeover: occupied.takeover }));
            })}>断开并连接</Button>
          </div>
        </section>
      </Modal>}
      {waiting && <section className="hg-my-tvs-pending">
        <div role="status">
          <h2>等待电视确认</h2>
          <p>{waiting.name}</p>
          {waiting.comparison && <p>请核对电视上的配对码 <strong className="hg-my-tvs-code">{waiting.comparison}</strong></p>}
        </div>
        <button onClick={() => void operate(async () => {
          await command({ kind: "cancelPair" });
          setWaiting(undefined);
        })} disabled={busy}>取消申请</button>
      </section>}
      <Notice error={error || devices?.error || ""}/>
      {!devices && busy && <p role="status">正在查找电视…</p>}
      {hasSaved && <section aria-labelledby={pageId + "-saved"}>
        <h2 id={pageId + "-saved"}>已配对</h2>
        <ul className="hg-my-tvs-list hg-my-tvs-saved">
          {devices?.saved.map(tv => {
            const name = tv.remark || tv.name;
            const rowId = pageId + "-" + tv.id;
            const ready = !tv.needsApproval && (tv.connected || tv.online);
            return <li className="hg-my-tvs-device" key={tv.id}>
              <div className="hg-my-tvs-identity">
                <span className="hg-my-tvs-device-icon"><ITelevision size={21}/></span>
                <div>
                  <h3 id={rowId}>{name}</h3>
                  <p><span className={ready ? "hg-my-tvs-online" : undefined}>{tv.needsApproval ? "需重新配对" : tv.connected ? "已连接" : tv.online ? "在线" : "离线"}</span> · {tv.id.slice(0, 6)}</p>
                </div>
              </div>
              <button className={ready ? "primary" : undefined} aria-describedby={rowId} disabled={busy || !!waiting} onClick={() => void operate(async () => {
                try { await pairReply(await command<PairReply>({ kind: tv.needsApproval ? "request" : "connect", id: tv.id })); }
                catch (cause) { await reload(); throw cause; }
              })}>{tv.needsApproval ? "重新配对" : tv.connected ? "打开遥控" : "连接"}</button>
              <button className="hg-my-tvs-icon-button" aria-label={`管理 ${name}`} aria-expanded={managing === tv.id} aria-controls={rowId + "-manage"} disabled={busy}
                onClick={() => setManaging(managing === tv.id ? undefined : tv.id)}><IMore size={20}/></button>
              <div id={rowId + "-manage"} className="hg-my-tvs-management" hidden={managing !== tv.id}>
                {tv.lastConnected > 0 && <p>最近连接 {new Date(tv.lastConnected * 1000).toLocaleString()}</p>}
                {editing?.id === tv.id ? <form onSubmit={event => {
                  event.preventDefault();
                  void operate(async () => {
                    await command({ kind: "rename", ...editing });
                    setEditing(undefined);
                    await reload();
                  });
                }}>
                  <label htmlFor={rowId + "-remark"}>电视备注</label>
                  <input id={rowId + "-remark"} value={editing.remark} maxLength={48} onChange={event => setEditing({ ...editing, remark: event.currentTarget.value })}/>
                  <div className="hg-my-tvs-actions">
                    <button type="submit" className="primary" disabled={busy}>保存</button>
                    <button type="button" onClick={() => setEditing(undefined)} disabled={busy}>取消</button>
                  </div>
                </form> : forgetting?.id === tv.id ? <div className="hg-my-tvs-confirm">
                  <h3>忘记 {name}？</h3>
                  <p>{onlyLocal ? "将从手机移除。电视上的授权可在电视的「我的 → 手机遥控」中清理。" : "将从手机移除设备，并撤销电视授权。"}</p>
                  <div className="hg-my-tvs-actions">
                    <button className="danger" disabled={busy} onClick={() => void forget()}>{onlyLocal ? "只从手机移除" : "忘记并撤销"}</button>
                    <button disabled={busy} onClick={() => setForgetting(undefined)}>取消</button>
                  </div>
                </div> : <div className="hg-my-tvs-actions">
                  <button disabled={busy} onClick={() => { setForgetting(undefined); setEditing({ id: tv.id, remark: tv.remark }); }}>编辑备注</button>
                  <button className="danger" disabled={busy} onClick={() => { setEditing(undefined); setForgetting(tv); setOnlyLocal(false); }}>忘记设备</button>
                </div>}
              </div>
            </li>;
          })}
        </ul>
      </section>}
      <section className="hg-my-tvs-add" aria-labelledby={pageId + "-add"}>
        <h2 id={pageId + "-add"}>添加电视</h2>
        {devices?.saved.length === 0 && !waiting && <p>在电视上打开「我的 → 手机遥控」，扫描二维码完成配对。</p>}
        <div className="hg-my-tvs-add-actions">
          <button className={hasSaved ? undefined : "primary"} disabled={busy || !!waiting} onClick={() => void operate(async () => {
            const scan = await command<{ link?: string }>({ kind: "scanCamera" });
            if (scan.link) await pairReply(await command<PairReply>({ kind: "scan", link: scan.link }));
          })}><IQrScan size={19}/>扫描电视二维码</button>
          <button aria-expanded={showLink} aria-controls={pageId + "-link"} onClick={() => setShowLink(!showLink)}><ILink size={18}/>粘贴链接</button>
        </div>
        <form id={pageId + "-link"} className="hg-my-tvs-link" hidden={!showLink} onSubmit={event => {
          event.preventDefault();
          void operate(async () => {
            await pairReply(await command<PairReply>({ kind: "scan", link }));
            setLink("");
          });
        }}>
          <input aria-label="电视扫码链接" placeholder="粘贴电视二维码链接" inputMode="url" value={link} onChange={event => setLink(event.currentTarget.value)}/>
          <button disabled={busy || !!waiting || !link.trim()}>连接</button>
        </form>
      </section>
      <section aria-labelledby={pageId + "-nearby"}>
        <div className="hg-my-tvs-section-heading">
          <h2 id={pageId + "-nearby"}>附近的电视</h2>
          <button className="hg-my-tvs-icon-button" aria-label="刷新附近的电视" disabled={busy} onClick={() => void operate(() => reload(true))}><IRefresh size={19}/></button>
        </div>
        {devices?.nearby.length === 0 && <p className="hg-my-tvs-empty">暂未发现电视。请确认手机和电视在同一网络。</p>}
        {!!devices?.nearby.length && <ul className="hg-my-tvs-list hg-my-tvs-nearby">
          {devices.nearby.map(tv => <li className="hg-my-tvs-device" key={tv.id}>
            <div className="hg-my-tvs-identity">
              <span className="hg-my-tvs-device-icon"><ITelevision size={21}/></span>
              <div><h3 id={pageId + "-" + tv.id}>{tv.name}</h3><p>{tv.id.slice(0, 6)}</p></div>
            </div>
            <button aria-describedby={pageId + "-" + tv.id} disabled={busy || !!waiting} onClick={() => void operate(async () => {
              await pairReply(await command<PairReply>({ kind: "request", id: tv.id }));
            })}>申请配对</button>
          </li>)}
        </ul>}
      </section>
  </section>;
}

function RemoteControl({ tv, onBack, onClose, openSmart }: {
  tv: Paired; onBack: () => void; onClose: (notice?: string) => void; openSmart: () => void;
}) {
  const surface = useRef<HTMLDivElement>(null);
  const voiceReply = useRef<((value: string | null) => void) | undefined>(undefined);
  const latest = useRef({ onClose, openSmart });
  latest.current = { onClose, openSmart };
  const [error, setError] = useState("");
  const [voice, setVoice] = useState(false);
  const [voiceMode, setVoiceMode] = useState<VoiceMode>("hold");

  function closeVoice(transcript: string | null = null) {
    voiceReply.current?.(transcript);
    voiceReply.current = undefined;
    setVoice(false);
  }

  useEffect(() => {
    let disposed = false;
    let controller: ReturnType<typeof mountRemote> | undefined;
    let capabilityTimer: number;
    let capabilityUpdate = 0;
    const element = surface.current!;
    const root = element.shadowRoot ?? element.attachShadow({ mode: "open" });
    async function updateCapabilities() {
      const update = ++capabilityUpdate;
      clearTimeout(capabilityTimer);
      const profile = await command<Devices>({ kind: "list", refresh: false });
      const voiceRequested = profile.voiceEnabled && profile.smart;
      const model = voiceRequested ? await command<VoiceModelProgress>({ kind: "voiceModelProgress" }) : undefined;
      const voice = voiceRequested ? await command<VoiceStatus>({ kind: "voiceStatus" }).catch(() => undefined) : undefined;
      if (disposed || update !== capabilityUpdate) return;
      controller?.setCapabilities(profile.smart, voice?.status === "ready");
      if (voice?.status !== "ready" && isInstallingModel(model)) {
        capabilityTimer = window.setTimeout(changed, 1000);
      }
    }
    const changed = () => void updateCapabilities().catch(cause => { if (!disposed) setError(message(cause)); });
    window.addEventListener(capabilityEvent, changed);
    void command<Assets>({ kind: "loadPage" }).then(({ html, css, smartCommands }) => {
      if (disposed) return;
      const parsed = new DOMParser().parseFromString(html, "text/html");
      const content = parsed.querySelector("[data-remote-surface]");
      if (!content) throw new Error("电视遥控页面与手机版本不兼容。");
      const cssNode = document.createElement("style");
      cssNode.textContent = css;
      root.replaceChildren(cssNode, document.importNode(content, true));
      controller = mountRemote(root, {
        name: tv.name, smartCommands, speechEnabled: false,
        request(path, body, playbackId, episodePage) {
          if (path === "state") return command({ kind: "state", playback: playbackId, page: episodePage });
          if (path === "disconnect") return command({ kind: "disconnect" });
          if (path === "action" && body) {
            const { id, action } = body;
            return action.kind === "transferPlugins"
              ? command({ kind: "transferPlugins", id, ids: action.ids })
              : command({ kind: "action", id, action });
          }
          return Promise.reject(new Error("未知的电视操作。"));
        },
        async listPlugins() {
          const plugins = await pluginCommand<InstalledPlugin[]>("list");
          return plugins.map(({ meta: { id, name, version } }) => ({ id, name, version }));
        },
        parseIntent: parseRemoteIntent,
        voice() {
          return new Promise(resolve => {
            voiceReply.current = resolve;
            setVoice(true);
          });
        },
        openVoiceSettings: () => latest.current.openSmart(),
        readDraft: () => drafts.get(tv.id) || "",
        writeDraft: draft => { if (draft) drafts.set(tv.id, draft); else drafts.delete(tv.id); },
        onClose: notice => latest.current.onClose(notice),
      });
      changed();
    }).catch(cause => {
      if (disposed) return;
      if (cause?.code === "offline") latest.current.onClose("与电视的连接已中断。草稿已保留，请重新连接。");
      else setError(message(cause));
    });
    return () => {
      disposed = true;
      clearTimeout(capabilityTimer);
      window.removeEventListener(capabilityEvent, changed);
      controller?.dispose();
      if (voiceReply.current) {
        voiceReply.current(null);
        voiceReply.current = undefined;
      }
    };
  }, [tv.id, tv.name]);

  return <section className="hg-phone-remote-control" aria-label="电视遥控">
    <div className="hg-my-tvs-section-heading"><h2>{tv.name}</h2><button onClick={onBack}>断开</button></div>
    <Notice error={error}/>
    <div className="hg-remote-shared-page" ref={surface}/>
    {voice && <VoiceDialog mode={voiceMode} setMode={setVoiceMode} close={closeVoice}/>}
  </section>;
}

function VoiceDialog({ mode, setMode, close }: {
  mode: VoiceMode;
  setMode: (mode: VoiceMode) => void;
  close: (text: string | null) => void;
}) {
  const [phase, setPhase] = useState<"idle" | "recording" | "finishing">("idle");
  const [preparing, setPreparing] = useState(true);
  const [transcript, setTranscript] = useState("");
  const [error, setError] = useState("");
  const recording = useRef<{ timer: number; stopping: boolean } | null>(null);
  const pointer = useRef<number | null>(null);

  function clear() {
    if (!recording.current) return;
    clearTimeout(recording.current.timer);
    recording.current = null;
  }

  function cancelRecording() {
    if (!recording.current) return;
    clear();
    void command({ kind: "voiceCancel" }).catch(() => {});
  }

  useEffect(() => {
    let open = true;
    void command({ kind: "voicePrepare" }).catch(cause => {
      if (open) setError(message(cause));
    }).finally(() => {
      if (open) setPreparing(false);
    });
    const removeBack = registerBackHandler(() => {
      cancelRecording();
      close(null);
      return true;
    }, 110);
    return () => {
      open = false;
      removeBack();
      cancelRecording();
    };
  }, []);

  function stop() {
    const session = recording.current;
    if (!session || session.stopping) return;
    session.stopping = true;
    clearTimeout(session.timer);
    setPhase("finishing");
    void command({ kind: "voiceStop" }).catch(cause => {
      if (recording.current !== session) return;
      cancelRecording();
      setError(message(cause));
      setPhase("idle");
    });
  }

  function start() {
    if (recording.current) return;
    const session = { timer: 0, stopping: false };
    recording.current = session;
    setPhase("recording");
    setTranscript("");
    setError("");

    const fail = (cause: unknown) => {
      if (recording.current !== session) return;
      cancelRecording();
      setError(message(cause));
      setPhase("idle");
    };
    const poll = async () => {
      if (recording.current !== session || session.stopping) return;
      try {
        const result = await command<VoiceProgress>({ kind: "voiceProgress" });
        if (recording.current !== session || session.stopping) return;
        setTranscript(result.text);
        if (mode === "auto" && result.endpoint && result.text.trim()) stop();
        else session.timer = window.setTimeout(poll, 150);
      } catch (cause) {
        fail(cause);
      }
    };
    void command<{ text: string }>({ kind: "voiceListen" }).then(({ text }) => {
      if (recording.current !== session) return;
      clear();
      if (text.trim()) close(text);
      else {
        setError("没有听清楚，请重试。");
        setPhase("idle");
      }
    }).catch(fail);
    session.timer = window.setTimeout(poll, 150);
  }

  return <div className="fixed inset-0 z-50 grid place-items-center bg-black/70">
    <section className="mx-4 w-[calc(100%-2rem)] max-w-md rounded-2xl bg-bg p-5 text-on" role="dialog" aria-modal="true" aria-label="离线语音指令">
      <h2 className="text-lg font-semibold">离线语音指令</h2>
      <div className="hg-voice-transcript" role="region" aria-label="实时转写" tabIndex={0}>
        {transcript || <span>说的话会显示在这里</span>}
      </div>
      <fieldset className="hg-voice-modes" aria-label="录音模式" disabled={phase !== "idle"}>
        <label><input type="radio" name="voice-mode" checked={mode === "hold"} onChange={() => setMode("hold")}/>按住说话</label>
        <label><input type="radio" name="voice-mode" checked={mode === "auto"} onChange={() => setMode("auto")}/>停顿自动发送</label>
      </fieldset>
      <p className="my-3 text-mut" role="status">{preparing ? "正在准备语音模型…"
        : phase === "finishing" ? "正在完成转写…"
        : phase === "recording" ? mode === "hold" ? "松手发送" : "正在听…"
        : mode === "hold" ? "按住录音，松手发送" : "开始后，说完即可自动发送"}</p>
      <Notice error={error}/>
      <div className="hpp-distribution-buttons">
        {mode === "hold" ? <button type="button" className="primary hg-voice-hold"
          disabled={phase === "finishing"}
          onContextMenu={event => event.preventDefault()}
          onPointerDown={event => {
            if (!event.isPrimary || event.button !== 0 || recording.current) return;
            pointer.current = event.pointerId;
            event.currentTarget.setPointerCapture(event.pointerId);
            start();
          }}
          onPointerUp={event => {
            if (pointer.current !== event.pointerId) return;
            pointer.current = null;
            stop();
          }}
          onLostPointerCapture={event => {
            if (pointer.current !== event.pointerId) return;
            pointer.current = null;
            cancelRecording();
            setPhase("idle");
            setTranscript("");
          }}
          onClick={event => {
            if (event.detail === 0) {
              if (recording.current) stop();
              else start();
            }
          }}>{phase === "recording" ? "松手发送" : "按住说话"}</button>
          : <button type="button" className="primary" disabled={phase === "finishing"}
            onClick={phase === "recording" ? stop : start}>{phase === "recording" ? "立即发送" : "开始录音"}</button>}
        <button onClick={() => { cancelRecording(); close(null); }}>取消</button>
        {error && <button onClick={() => void command({ kind: "voiceSettings" }).catch(cause => setError(message(cause)))}>系统设置</button>}
      </div>
    </section>
  </div>;
}

const commandExamples = [
  { label: "搜索作品", chinese: ["帮我找一下火影忍者"], english: ["Search for Naruto"] },
  { label: "暂停与续播", chinese: ["暂停", "继续播放", "接着看上次那部"], english: ["Pause playback", "Resume playback", "Resume what I was watching"] },
  { label: "进度与片头", chinese: ["快进两分三十秒", "倒回十秒", "跳到十二分三十秒", "这集从头播", "跳过片头"], english: ["Fast forward two minutes and thirty seconds", "Jump to 12:30", "Restart this episode", "Skip intro"] },
  { label: "切集与选集", chinese: ["上一集", "看下一集", "看第八集", "播放第二季第三集", "打开选集"], english: ["Previous episode", "Next episode", "Play episode eight", "Play episode three of season two", "Show episodes"] },
  { label: "倍速、字幕与声音", chinese: ["切到一点五倍", "恢复正常速度", "打开中文字幕", "关闭字幕", "静音", "恢复声音"], english: ["Set playback speed to 1.5x", "Normal speed", "Show Chinese subtitles", "Turn subtitles off", "Mute", "Unmute"] },
  { label: "连播与播放状态", chinese: ["这一集播完就停", "继续连播", "看到第几集了", "这集还剩多久"], english: ["Stop after this episode", "Resume autoplay", "What episode is this", "How much time is left"] },
  { label: "本地片库", chinese: ["收藏这部", "追更这部"], english: ["Favorite this show", "Follow this show"] },
  { label: "打开换源", chinese: ["换个片源"], english: ["Switch sources"] },
];

export function SmartRemoteSettings({ onBack }: { onBack: () => void }) {
  const [enabled, setEnabled] = useState(false);
  const [voiceEnabled, setVoiceEnabled] = useState(true);
  const [voice, setVoice] = useState<VoiceStatus>();
  const [model, setModel] = useState<VoiceModelProgress>();
  const [starting, setStarting] = useState(false);
  const [downloadComplete, setDownloadComplete] = useState(false);
  const [error, setError] = useState("");
  const report = (cause: unknown) => setError(message(cause));
  const downloading = isInstallingModel(model);
  useEffect(() => {
    void command<Devices>({ kind: "list", refresh: false }).then(value => {
      setEnabled(value.smart);
      setVoiceEnabled(value.voiceEnabled);
    }).catch(report);
  }, []);
  useEffect(() => {
    let live = true;
    let timer: number;
    const read = async () => {
      try {
        const next = await command<VoiceModelProgress>({ kind: "voiceModelProgress" });
        if (!live) return;
        if (isInstallingModel(next)) {
          setModel(next);
          timer = window.setTimeout(read, 800);
        } else {
          const status = await command<VoiceStatus>({ kind: "voiceStatus" });
          if (live) {
            setModel(next);
            setVoice(status);
            if (downloading && next.state === "idle") setDownloadComplete(true);
          }
        }
      } catch (cause) {
        if (live) report(cause);
      }
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") {
        clearTimeout(timer);
        void read();
      }
    };
    void read();
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      live = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [downloading]);
  useEffect(() => {
    if (voice?.status === "ready") window.dispatchEvent(new Event(capabilityEvent));
  }, [voice?.status]);

  const needsModel = voice?.status === "unavailable";
  const modelUnreadable = needsModel && downloadComplete && model?.state === "idle";
  const modelError = modelUnreadable ? "当前应用无法读取已下载的模型，请更新应用。"
    : needsModel && model?.state === "failed" ? model.message : "";
  const voiceDescription = model?.state === "preparing" ? "正在校验并安装模型"
    : starting || model?.state === "downloading" ? "正在下载语音模型"
    : modelUnreadable ? "模型已下载，暂不可用"
    : modelError ? "模型下载失败"
    : needsModel ? "需下载语音模型"
    : !voice ? "正在检查…"
    : !enabled ? "已下载 · 开启智能服务后可用"
    : !voiceEnabled ? "已下载 · 已关闭"
    : "已下载 · 普通话、英语可用";

  async function downloadModel() {
    setStarting(true);
    setDownloadComplete(false);
    setError("");
    try {
      const next = await command<VoiceModelProgress>({ kind: "voiceModelDownload" });
      if (next.state === "idle") {
        setVoice(await command<VoiceStatus>({ kind: "voiceStatus" }));
        setDownloadComplete(true);
      }
      setModel(next);
      window.dispatchEvent(new Event(capabilityEvent));
    } catch (cause) {
      report(cause);
    } finally {
      setStarting(false);
    }
  }

  return <BrowseFrame className="hg-smart-remote-page" title="智能服务" tools={
    <IconButton aria-label="返回" onClick={onBack}><IBack size={19}/></IconButton>
  }>
    <Panel as="section" className="hg-smart-command" aria-label="语音指令">
      <div className="hg-smart-row">
        <span className="hg-smart-icon"><ISparkF size={24}/></span>
        <div>
          <h2>语音指令</h2>
          <p>可离线使用</p>
        </div>
        <div className="hg-smart-control">
          <Toggle label="开启智能服务" on={enabled} onChange={value => {
            setError("");
            void command({ kind: "smart", enabled: value }).then(() => {
              setEnabled(value);
              window.dispatchEvent(new Event(capabilityEvent));
            }).catch(report);
          }}/>
        </div>
      </div>
    </Panel>
    <section className="hg-smart-voice" aria-label="离线语音">
      <div className="hg-smart-row">
        <span className="hg-smart-icon"><IMic size={21}/></span>
        <div>
          <h2>离线语音</h2>
          <p role="status" data-voice-state={modelError ? "failed" : enabled && voiceEnabled ? voice?.status : undefined}>{voiceDescription}</p>
        </div>
        {enabled && <div className="hg-smart-control">
          <Toggle label="离线语音" on={voiceEnabled} onChange={value => {
            setError("");
            void command({ kind: "voicePreference", enabled: value }).then(() => {
              setVoiceEnabled(value);
              window.dispatchEvent(new Event(capabilityEvent));
            }).catch(report);
          }}/>
        </div>}
      </div>
      {(needsModel || downloading) && <div className="hg-smart-voice-detail">
        {model?.state === "downloading" && <div className="hg-smart-model-progress">
          <progress aria-label="语音模型下载进度" value={model.percent} max={100}/>
          <span>{model.percent}%</span>
        </div>}
        {!downloading && <>
          <Notice error={modelError}/>
          {!modelUnreadable && <>
            <p>下载约 134 MB · 普通话、英语实时转写</p>
            <div className="hg-smart-actions">
              <Button variant="primary" disabled={starting} onClick={() => void downloadModel()}>
                <IDownload size={17}/>{modelError ? "重试下载" : "下载语音模型"}
              </Button>
            </div>
          </>}
        </>}
      </div>}
      {!downloading && enabled && voiceEnabled && voice?.status === "ready" && <div className="hg-smart-voice-detail">
        <div className="hg-smart-actions">
          <Button onClick={() => {
            setError("");
            void command({ kind: "voiceSettings" }).catch(report);
          }}><ISettings size={17}/>系统设置</Button>
        </div>
      </div>}
    </section>
    <Notice error={error}/>
    <details className="hg-smart-guide">
      <summary><IFileText size={20}/>指令说明书<IChevronDown size={16}/></summary>
      <dl>
        <div>
          <dt>开始使用</dt>
          <dd>开启「语音指令」。下载模型后，开启「离线语音」。连接 PC 或电视后，点遥控页的「语音」。首次录音时，允许麦克风权限。</dd>
        </div>
        <div>
          <dt>按住说话</dt>
          <dd>按住按钮开始说话，松手发送。</dd>
        </div>
        <div>
          <dt>停顿自动发送</dt>
          <dd>点「开始录音」，说完停顿后自动发送，也可以点「立即发送」。</dd>
        </div>
        <div>
          <dt>实时转写</dt>
          <dd>说话时，面板顶部会显示转写文字。支持普通话、英语和中英混说。</dd>
        </div>
        <div>
          <dt>语音填字</dt>
          <dd>先在 PC 或电视上选中可编辑的输入框。语音未匹配到指令时，手机会把转写文字直接填入该输入框。没有可用输入框时，手机会提示你先选中。</dd>
        </div>
      </dl>
      <h3 className="hg-smart-guide-heading">指令示例</h3>
      <dl className="hg-smart-guide-examples">
        {commandExamples.map(({ label, chinese, english }) => <div key={label}>
          <dt>{label}</dt>
          <dd>{chinese.map(example => <q key={example}>{example}</q>)}</dd>
          <dd lang="en">{english.map(example => <q key={example}>{example}</q>)}</dd>
        </div>)}
      </dl>
    </details>
  </BrowseFrame>;
}
