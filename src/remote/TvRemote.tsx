import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState } from "react";
import { registerBackHandler } from "../back";
import { Button } from "../components/ui";
import { GlassCard } from "../components/liquid-glass/glass-card";
import { Switch } from "../components/liquid-glass/controls/Switch";
import { FREETV_DIALOG_OPTICS, useGlassPreferences } from "../components/liquidGlassSupport";
import { activeRemoteField, currentRemotePlayback, type TvAction } from "./tvActions";
import type { ActivePlaybackHandoff, HandoffKey, PlaybackHandoffTarget } from "./playbackHandoff";
import "./tv-remote.css";

type PairCode = { svg: string; validForMs: number };
type Peer = { kind: "browser" } | { kind: "app"; name: string; install: string };
type Connection = Peer & { id: string; startedAt: number };
type Approval = { id: string; name: string; shortId: string; code: string };
type Phone = { id: string; name: string; blocked: boolean; changedAt: number; lastConnectedAt: number | null };
type TvStatus = { connection: Connection | null; approval: Approval | null; phones: Phone[] };
type Poll = TvStatus & {
  playbackId: string | null;
  activeHandoff: ActivePlaybackHandoff | null;
  pending: { ticket: string; requestId: number; action: TvAction | { kind: "startPlaybackHandoff"; target: PlaybackHandoffTarget } } | null;
  revision?: number;
};
type HandoffReceiver = {
  active: (snapshot: ActivePlaybackHandoff | null) => void;
  accept: (key: HandoffKey, target: PlaybackHandoffTarget) => string;
};
const emptyStatus: TvStatus = { connection: null, approval: null, phones: [] };
const remotePreference = "hghub.tvRemoteEnabled";

export function useTvRemote(isTv: boolean, execute: (action: TvAction) => string | Promise<string>, handoff?: HandoffReceiver) {
  const [enabled, setEnabled] = useState(false);
  const [changing, setChanging] = useState(false);
  const [status, setStatus] = useState(emptyStatus);
  const [error, setError] = useState("");
  const [network, setNetwork] = useState("");
  const executeRef = useRef(execute);
  const handoffRef = useRef(handoff);
  handoffRef.current = handoff;
  const requests = useRef(Promise.resolve());
  useEffect(() => { executeRef.current = execute; });
  useEffect(() => {
    if (!isTv || !enabled) return;
    let active = true;
    const timer = window.setInterval(() => {
      void invoke<string | null>("tv_remote_start", { refresh: true })
        .then(warning => { if (active) setNetwork(warning ?? ""); })
        .catch(cause => { if (active) setNetwork(String(cause)); });
    }, 7000);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, [isTv, enabled]);
  useEffect(() => {
    if (!isTv || !enabled) return;
    let disposed = false;
    let timer: number;
    let publishedPlayback: string | null = null;
    let afterRevision: number | undefined;
    let consecutiveErrors = 0;
    async function poll() {
      let nextDelay = 200;
      try {
        const target = activeRemoteField();
        const current = currentRemotePlayback();
        const result = await invoke<Poll>("tv_remote_poll", {
          handoffReady: !!handoffRef.current,
          field: target ? { id: target.id, label: target.label, appOnly: target.appOnly } : null,
          playback: (current?.id ?? null) === publishedPlayback ? null : { current },
          afterRevision,
        });
        if (disposed) return;
        const { pending, playbackId, activeHandoff, revision, ...details } = result;
        consecutiveErrors = 0;
        afterRevision = !pending && typeof revision === "number" ? revision : undefined;
        handoffRef.current?.active(activeHandoff ?? null);
        publishedPlayback = playbackId ?? null;
        setStatus(current => JSON.stringify(current) === JSON.stringify(details) ? current : details);
        setError("");
        if (pending) {
          const { ticket, action } = pending;
          let message: string;
          try {
            if (action.kind === "startPlaybackHandoff") {
              message = result.connection && handoffRef.current
                ? handoffRef.current.accept({ connectionId: result.connection.id, requestId: pending.requestId }, action.target)
                : "电视暂时无法接力。";
            } else message = await executeRef.current(action);
          }
          catch { message = "电视未能执行操作。"; }
          if (!disposed) await invoke("tv_remote_finish", { ticket, message });
        }
      } catch (cause) {
        afterRevision = undefined;
        consecutiveErrors = Math.min(consecutiveErrors + 1, 10);
        nextDelay = Math.min(2000, 200 * consecutiveErrors);
        if (!disposed) {
          handoffRef.current?.active(null);
          setStatus(current => current.connection || current.approval ? { ...emptyStatus, phones: current.phones } : current);
          setError(String(cause));
        }
      } finally {
        if (!disposed) timer = window.setTimeout(poll, nextDelay);
      }
    }
    void poll();
    return () => {
      disposed = true;
      handoffRef.current?.active(null);
      clearTimeout(timer);
    };
  }, [isTv, enabled]);

  const enqueue = useCallback(<T,>(work: () => Promise<T>) => {
    const request = requests.current.then(work);
    requests.current = request.then(() => undefined, () => undefined);
    return request;
  }, []);

  const changeService = useCallback((on: boolean, { persist = false } = {}) => enqueue(async () => {
    setChanging(true);
    try {
      if (on) {
        setEnabled(true);
        try {
          const warning = await invoke<string | null>("tv_remote_start");
          setNetwork(warning ?? "");
        } catch (cause) {
          setNetwork(String(cause));
        }
      } else {
        await invoke("tv_remote_stop");
        setEnabled(false);
        setStatus(current => ({ ...emptyStatus, phones: current.phones }));
        setError("");
        setNetwork("");
      }
      if (persist) localStorage.setItem(remotePreference, String(on));
    } finally {
      setChanging(false);
    }
  }), [enqueue]);

  useEffect(() => {
    if (isTv && localStorage.getItem(remotePreference) !== "false") {
      void changeService(true).catch(cause => setNetwork(String(cause)));
    }
  }, [isTv, changeService]);

  const requestCode = useCallback((visible: boolean) =>
    enqueue(() => invoke<PairCode | null>("tv_remote_code", { visible })), [enqueue]);

  async function disconnect() {
    await invoke("tv_remote_disconnect");
    setStatus(current => ({ ...current, connection: null }));
  }

  async function refreshPhones() {
    const phones = await invoke<Phone[]>("tv_remote_devices");
    setStatus(current => ({ ...current, phones }));
  }

  return {
    requestCode, enabled, changing, connected: !!status.connection, disconnect, refreshPhones,
    setServiceEnabled: (on: boolean) => changeService(on, { persist: true }),
    stopService: () => changeService(false),
    error: network || error, ...status,
  };
}

export function TvPairingPrompt({ approval, onRequestEnd }: { approval: Approval; onRequestEnd: () => void }) {
  const { theme } = useGlassPreferences();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function decide(decision: "allow" | "deny" | "block") {
    if (busy) return;
    setBusy(true);
    try {
      await invoke("tv_remote_decide", { id: approval.id, decision });
      onRequestEnd();
    } catch (cause) {
      setError(String(cause));
      setBusy(false);
    }
  }
  useEffect(() => registerBackHandler(() => { void decide("deny"); return true; }, 100), [approval.id, busy]);
  return <div className="fixed inset-0 z-[60] grid place-items-center bg-black/70" data-tv-modal data-tv-local>
    <GlassCard as="section" blur={12} tint={theme === "dark" ? 0.78 : 0.88} optics={FREETV_DIALOG_OPTICS} className="w-full max-w-lg rounded-2xl border border-border bg-bg p-6 text-on" role="dialog" aria-modal="true" aria-labelledby="remote-approval-title">
      <h2 id="remote-approval-title" className="text-lg font-semibold">允许手机遥控电视？</h2>
      <p className="mt-3 break-all">{approval.name} · {approval.shortId}</p>
      {approval.code && <p className="mt-3 text-mut">请确认手机上显示 <strong className="font-mono text-on">{approval.code}</strong></p>}
      <div className="mt-5 flex flex-wrap gap-3">
        <Button variant="primary" size="sm" disabled={busy} onClick={() => void decide("allow")}>允许</Button>
        <Button size="sm" data-tv-initial disabled={busy} onClick={() => void decide("deny")}>拒绝本次</Button>
        <Button size="sm" className="text-mut" disabled={busy} onClick={() => void decide("block")}>永久拒绝</Button>
      </div>
      {error && <p className="mt-3 text-mut" role="status">{error}</p>}
    </GlassCard>
  </div>;
}

export function TvRemotePanel({ remote, onClose }: {
  remote: ReturnType<typeof useTvRemote>;
  onClose: () => void;
}) {
  const { theme } = useGlassPreferences();
  const [code, setCode] = useState<PairCode | null>(null);
  const [seconds, setSeconds] = useState(0);
  const [working, setWorking] = useState(false);
  const [loadingCode, setLoadingCode] = useState(false);
  const [error, setError] = useState("");
  const accessTime = useRef(0);
  const openedWhileConnected = useRef(remote.connected);
  const initialConnection = useRef(remote.connection?.id);
  const lifetime = useRef<{ pending: boolean } | null>(null);
  const { requestCode } = remote;
  const busy = working || loadingCode || remote.changing;

  const showCode = useCallback(async () => {
    const active = lifetime.current;
    if (!active || active.pending) return;
    active.pending = true;
    setLoadingCode(true);
    setError("");
    try {
      const next = await requestCode(true);
      if (lifetime.current !== active) return;
      if (!next) throw new Error("未能生成二维码。");
      accessTime.current = Date.now() + next.validForMs;
      setSeconds(Math.ceil(next.validForMs / 1_000));
      setCode(next);
    } catch (cause) {
      if (lifetime.current === active) setError(String(cause));
    } finally {
      active.pending = false;
      if (lifetime.current === active) setLoadingCode(false);
    }
  }, [requestCode]);

  useEffect(() => registerBackHandler(() => { if (!working) onClose(); return true; }, 50), [onClose, working]);
  useEffect(() => {
    if (remote.connection && code && (!openedWhileConnected.current || remote.connection.id !== initialConnection.current)) onClose();
  }, [remote.connection, code, onClose]);
  useEffect(() => {
    void remote.refreshPhones().catch(cause => setError(String(cause)));
  }, []);
  useEffect(() => {
    if (!remote.enabled || remote.changing) return;
    lifetime.current = { pending: false };
    if (!openedWhileConnected.current) void showCode();
    return () => {
      lifetime.current = null;
      void requestCode(false).catch(() => {});
    };
  }, [remote.enabled, remote.changing, requestCode, showCode]);
  useEffect(() => {
    if (!code || working) return;
    const timer = window.setInterval(() => {
      const remaining = Math.max(0, Math.ceil((accessTime.current - Date.now()) / 1_000));
      setSeconds(remaining);
      if (remaining === 0) {
        window.clearInterval(timer);
        void showCode();
      }
    }, 500);
    return () => clearInterval(timer);
  }, [code, showCode, working]);

  async function run(work: () => Promise<void>) {
    setWorking(true);
    setError("");
    try { await work(); }
    catch (cause) { setError(String(cause)); }
    finally { setWorking(false); }
  }

  return <div className="tv-remote-overlay fixed inset-0 z-50 grid place-items-center bg-black/70" data-tv-modal data-tv-local>
    <GlassCard as="section" blur={12} tint={theme === "dark" ? 0.78 : 0.88} optics={FREETV_DIALOG_OPTICS} className="tv-remote-dialog w-full max-w-lg rounded-2xl border border-border bg-bg p-6 text-on" data-has-devices={remote.phones.length > 0 || undefined} role="dialog" aria-modal="true" aria-labelledby="tv-remote-title">
      <header className="tv-remote-header flex items-center justify-between gap-4">
        <h2 id="tv-remote-title" className="text-lg font-semibold">手机遥控</h2>
        <Button size="sm" disabled={working} onClick={onClose}>关闭</Button>
      </header>
      <div className="tv-remote-switch">
        <Switch size="md" theme={theme} color="#30d158" data-tv-initial ariaLabel="允许手机遥控" label="允许手机遥控" labelSide="left" checked={remote.enabled} disabled={busy}
          onChange={next => void run(async () => {
            if (!next) {
              setCode(null);
              setSeconds(0);
            }
            await remote.setServiceEnabled(next);
          })}/>
      </div>
      {remote.enabled && !remote.changing && remote.connection && <div className="tv-remote-connection mt-4">
        <p role="status">{remote.connection.kind === "app" ? `${remote.connection.name} · App 已连接` : "浏览器临时连接"}</p>
        <p className="mt-1 text-sm text-mut">连接于 {new Date(remote.connection.startedAt * 1000).toLocaleString()}</p>
        <Button size="sm" className="mt-3" disabled={busy} onClick={() => void run(async () => {
          await remote.disconnect();
          setCode(null);
        })}>断开连接</Button>
      </div>}
      {remote.enabled && !remote.changing && <div className="tv-remote-scan mt-4" data-has-code={(code && seconds > 0) || undefined}>
        {code && seconds > 0 && <div className="tv-remote-pair flex items-center gap-5">
          <img className="h-40 w-40 shrink-0 rounded-lg bg-white" alt="手机遥控二维码" src={`data:image/svg+xml,${encodeURIComponent(code.svg)}`}/>
          <div>
            <p>用 FreeTV App 或系统相机扫码。</p>
            <p role="status" className="mt-2 text-mut">{seconds} 秒内有效</p>
          </div>
        </div>}
        {loadingCode && seconds === 0 && <p role="status" className="text-mut">正在生成二维码…</p>}
        {!loadingCode && code && seconds === 0 && <p role="status" className="text-mut">二维码已过期。</p>}
        <Button size="sm" className="mt-3" disabled={busy} onClick={() => void showCode()}>
          {code ? "刷新二维码" : "显示二维码"}
        </Button>
      </div>}
      {remote.phones.length > 0 && <div className="tv-remote-devices mt-4 max-h-[28vh] overflow-y-auto border-t border-border pt-3">
        {[false, true].map(blocked => {
          const phones = remote.phones.filter(phone => phone.blocked === blocked);
          return <section key={String(blocked)} data-empty={phones.length === 0 || undefined} className="mb-3">
            <h3 className="font-medium">{blocked ? "永久拒绝" : "已允许设备"}</h3>
            {phones.map(phone => <div key={phone.id} className="flex items-center gap-3 py-2">
              <div className="min-w-0 flex-1">
                <p className="break-all">{phone.name} · {phone.id.slice(0, 6)}</p>
                <p className="text-sm text-mut">
                  {blocked ? "拒绝于 " : "允许于 "}
                  {new Date(phone.changedAt * 1000).toLocaleString()}
                </p>
                {!blocked && phone.lastConnectedAt !== null && <p className="text-sm text-mut">
                  最近连接 {new Date(phone.lastConnectedAt * 1000).toLocaleString()}
                </p>}
              </div>
              <Button size="sm" disabled={busy} onClick={() => void run(async () => {
                await invoke("tv_remote_manage", { install: phone.id, blocked });
                await remote.refreshPhones();
                setCode(null);
              })}>{blocked ? "解除拒绝" : "撤销授权"}</Button>
            </div>)}
          </section>;
        })}
      </div>}
      {(error || remote.error) && <p role="status" className="tv-remote-message mt-3 text-mut">{error || remote.error}</p>}
    </GlassCard>
  </div>;
}
