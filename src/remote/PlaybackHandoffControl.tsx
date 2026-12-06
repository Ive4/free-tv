import { useEffect, useRef, useState } from "react";
import { registerBackHandler } from "../back";
import { Modal } from "../components/ui";
import { ITelevision } from "../icons";
import { phoneCommand, type Devices, type HandoffConnection, type Occupied, type SavedTv } from "./phoneClient";
import type { HandoffFailure, PlaybackHandoffReceipt, PlaybackHandoffTarget } from "./playbackHandoff";

type Input = {
  playbackId: string;
  getTarget: () => PlaybackHandoffTarget;
  pause: () => void;
};
type Attempt = {
  playbackId: string;
  target: PlaybackHandoffTarget;
  cancelled: boolean;
  choosing: boolean;
  cancelRemote?: () => Promise<null>;
};
type View =
  | { kind: "choose"; devices: SavedTv[] }
  | { kind: "pending"; message: string }
  | { kind: "finished"; message: string; missingSource?: SavedTv };

const failures: Record<HandoffFailure, string> = {
  busy: "电视正在处理其他操作。",
  sourceMissing: "电视未安装当前片源。",
  sourceUnavailable: "当前片源在电视上不可用。",
  episodeUnavailable: "当前分集在电视上不可用。",
  positionUnavailable: "电视无法定位到手机发送的位置。",
  loginRequired: "请先在电视上登录片源。",
  resolverRequired: "请在电视上选择解析器。",
  playbackFailed: "电视播放失败。",
};

function messageForError(cause: unknown) {
  if (cause && typeof cause === "object" && "message" in cause && typeof cause.message === "string") return cause.message;
  return "电视接力结果未确认。";
}

export function usePlaybackHandoffControl(input: Input | null) {
  const latest = useRef(input);
  latest.current = input;
  const current = useRef<Attempt | null>(null);
  const [view, setView] = useState<View | null>(null);

  function isCurrent(attempt: Attempt) {
    return current.current === attempt && !attempt.cancelled && latest.current?.playbackId === attempt.playbackId;
  }

  function discard() {
    const attempt = current.current;
    if (!attempt) return;
    attempt.cancelled = true;
    void attempt.cancelRemote?.();
    if (attempt.choosing) current.current = null;
  }

  function cancel() {
    discard();
    setView(null);
  }

  async function useConnection(device: SavedTv, run: (connection: HandoffConnection) => Promise<void>) {
    const connection = await phoneCommand<HandoffConnection | Occupied>({ kind: "handoffOpen", deviceId: device.id });
    if (connection.kind === "occupied") throw new Error("电视已有客户端连接。");
    try {
      if (!connection.supported) throw new Error("请更新电视端应用后再试。");
      await run(connection);
    } finally {
      if (connection.created) {
        await phoneCommand({ kind: "handoffClose", connectionId: connection.connectionId }).catch(() => {});
      }
    }
  }

  async function send(attempt: Attempt, device: SavedTv) {
    attempt.choosing = false;
    setView({ kind: "pending", message: "电视正在打开" });
    try {
      await useConnection(device, async ({ connectionId }) => {
        if (!isCurrent(attempt)) return;
        const { requestId } = await phoneCommand<{ requestId: number }>({
          kind: "handoffStart", connectionId, target: attempt.target,
        });
        let terminal = false;
        let cancellation: Promise<null> | undefined;
        const cancelRemote = () => cancellation ??= phoneCommand<null>({
          kind: "handoffCancel", connectionId, requestId,
        }).catch(() => null);
        attempt.cancelRemote = cancelRemote;
        try {
          const deadline = performance.now() + 120_000;
          while (isCurrent(attempt) && performance.now() < deadline) {
            const receipt = await phoneCommand<PlaybackHandoffReceipt | null>({
              kind: "handoffState", connectionId, requestId,
            }).catch(() => null);
            if (!isCurrent(attempt)) return;
            if (!receipt || receipt.requestId !== requestId) break;
            switch (receipt.phase) {
              case "playing":
                terminal = true;
                latest.current?.pause();
                setView({ kind: "finished", message: "已在电视上播放" });
                return;
              case "failed":
                terminal = true;
                setView({ kind: "finished", message: failures[receipt.reason],
                  missingSource: receipt.reason === "sourceMissing" ? device : undefined });
                return;
              case "cancelled":
                terminal = true;
                setView({ kind: "finished", message: receipt.reason === "timedOut" ? "电视接力已超时。" : "电视已取消接力。" });
                return;
              default:
                setView({ kind: "pending", message: receipt.phase === "confirming" ? "等电视确认" : "电视正在打开" });
            }
            await new Promise<void>(resolve => window.setTimeout(resolve, 350));
          }
          if (isCurrent(attempt)) setView({ kind: "finished", message: "电视接力结果未确认。" });
        } finally {
          attempt.cancelRemote = undefined;
          if (!terminal) await cancelRemote();
        }
      });
    } catch (cause) {
      if (isCurrent(attempt)) setView({ kind: "finished", message: messageForError(cause) });
    } finally {
      if (current.current === attempt) current.current = null;
    }
  }

  async function choose() {
    if (!input || current.current) return;
    const attempt = { playbackId: input.playbackId, target: input.getTarget(), cancelled: false, choosing: false };
    current.current = attempt;
    setView({ kind: "pending", message: "正在查找已配对电视" });
    try {
      let devices = (await phoneCommand<Devices>({ kind: "list", refresh: false })).saved;
      if (!isCurrent(attempt)) { current.current = null; return; }
      if (!devices.length) {
        current.current = null;
        setView({ kind: "finished", message: "请先在「我的 → 电视」中配对。" });
        return;
      }
      if (!devices.some(device => device.connected || device.online)) {
        devices = (await phoneCommand<Devices>({ kind: "list", refresh: true })).saved;
        if (!isCurrent(attempt)) { current.current = null; return; }
      }
      const selected = devices.find(device => device.connected) ?? (devices.length === 1 ? devices[0] : undefined);
      if (selected) await send(attempt, selected);
      else { attempt.choosing = true; setView({ kind: "choose", devices }); }
    } catch (cause) {
      if (isCurrent(attempt)) setView({ kind: "finished", message: messageForError(cause) });
      if (current.current === attempt) current.current = null;
    }
  }

  async function transfer(device: SavedTv) {
    if (!input || current.current) return;
    const attempt = { playbackId: input.playbackId, target: input.getTarget(), cancelled: false, choosing: false };
    current.current = attempt;
    setView({ kind: "pending", message: "正在向电视发送片源" });
    try {
      await useConnection(device, async ({ connectionId }) => {
        if (!isCurrent(attempt)) return;
        const { message } = await phoneCommand<{ message: string }>({
          kind: "handoffTransferSource", connectionId, pluginId: attempt.target.pluginId,
        });
        if (isCurrent(attempt)) setView({ kind: "finished", message });
      });
    } catch (cause) {
      if (isCurrent(attempt)) setView({ kind: "finished", message: messageForError(cause) });
    } finally {
      if (current.current === attempt) current.current = null;
    }
  }

  useEffect(() => {
    setView(null);
    const hide = () => { if (document.hidden) cancel(); };
    document.addEventListener("visibilitychange", hide);
    return () => {
      discard();
      document.removeEventListener("visibilitychange", hide);
    };
  }, [input?.playbackId]);
  useEffect(() => {
    if (!view) return;
    return registerBackHandler(() => {
      cancel();
      return true;
    }, 80);
  }, [view]);

  return {
    trigger: input && <button type="button" className="player-control" aria-label="在电视上继续看"
      title="在电视上继续看" onClick={() => void choose()}><ITelevision size={19}/></button>,
    overlay: view && <Modal open onClose={cancel}>
      <section role="dialog" aria-modal="true" aria-label="在电视上继续看" className="p-5">
        <h2 className="text-lg font-semibold">在电视上继续看</h2>
        {view.kind === "choose" ? (
          <div className="mt-3 flex flex-col gap-2">
            {view.devices.map(device => <button type="button" className="hg-chip-strong min-h-10 px-4 text-left"
              key={device.id} onClick={() => { if (current.current) void send(current.current, device); }}>
              {device.remark || device.name}
            </button>)}
          </div>
        ) : <p className="mt-3" role="status">{view.message}</p>}
        <div className="mt-5 flex gap-3">
          {view.kind === "finished" && view.missingSource &&
            <button type="button" className="hg-chip-strong h-10 px-4" onClick={() => {
              if (view.missingSource) void transfer(view.missingSource);
            }}>导入手机插件</button>}
          <button type="button" className="hg-chip-strong h-10 px-4" onClick={cancel}>
            {view.kind === "finished" ? "完成" : "取消"}
          </button>
        </div>
      </section>
    </Modal>,
  };
}
