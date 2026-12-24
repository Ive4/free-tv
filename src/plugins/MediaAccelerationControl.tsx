import { useCallback, useEffect, useRef, useState } from "react";
import { registerBackHandler } from "../back";
import { IBoltF } from "../icons";
import { Toggle } from "../components/ui";
import {
  pluginCommand,
  pluginError,
  type MediaAccelerationMode,
  type MediaAccelerationStatus,
  type PreparedMedia,
  type ProxyConfig,
} from "./client";

const MODE_LABELS: Record<MediaAccelerationMode, string> = {
  progressive: "渐进并发",
  hls: "HLS 预取",
  hlsByterange: "ByteRange 预取",
  dash: "DASH 加速",
  attachedDownload: "边下边播",
  torrent: "BT 分片",
  local: "本地播放",
  none: "单连接",
};

function badgeLabel(status: MediaAccelerationStatus | null): string {
  if (!status) return "加速";
  if (!status.enabled) return "已关";
  if (status.active && status.multiNode.state === "active") return "多节点";
  if (status.active) return "多连";
  return "单连";
}

function multiNodeText(status: MediaAccelerationStatus | null): string {
  const mn = status?.multiNode;
  if (!mn || mn.state === "unavailable") return "需内置代理";
  if (mn.state === "off") return "已关闭";
  if (mn.state === "fallback") return "已回退单节点";
  return mn.nodeCount >= 2 ? `${mn.nodeCount} 节点` : "已启用";
}

export interface MediaAccelerationController {
  status: MediaAccelerationStatus | null;
  busy: boolean;
  error: string;
  toggleAcceleration: (enabled: boolean) => void;
  toggleMultiNode: (enabled: boolean) => void;
}

export function useMediaAcceleration(
  media: PreparedMedia | null,
  active: boolean,
  open: boolean,
): MediaAccelerationController {
  const [status, setStatus] = useState<MediaAccelerationStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const seqRef = useRef(0);
  const mountedRef = useRef(true);
  const sessionId = media?.sessionId;
  const version = media?.version;

  const refresh = useCallback(async () => {
    const seq = ++seqRef.current;
    try {
      const next = await pluginCommand<MediaAccelerationStatus>("media.acceleration.status", {
        ...(sessionId ? { sessionId, version } : {}),
      });
      if (mountedRef.current && seq === seqRef.current) {
        setStatus(next);
      }
    } catch (failure) {
      if (mountedRef.current && seq === seqRef.current) {
        setError(pluginError(failure));
      }
    }
  }, [sessionId, version]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (!active) return;
    setError("");
    void refresh();
    const t1 = window.setTimeout(() => { void refresh(); }, 350);
    const t2 = window.setTimeout(() => { void refresh(); }, 1200);
    const onChanged = () => { void refresh(); };
    window.addEventListener("hpp.acceleration.changed", onChanged);
    window.addEventListener("hpp.proxy.changed", onChanged);
    return () => {
      window.clearTimeout(t1);
      window.clearTimeout(t2);
      window.removeEventListener("hpp.acceleration.changed", onChanged);
      window.removeEventListener("hpp.proxy.changed", onChanged);
    };
  }, [active, refresh]);

  useEffect(() => {
    if (!active) return;
    if (open) {
      void refresh();
      const timer = window.setInterval(() => {
        if (document.visibilityState === "visible") void refresh();
      }, 1000);
      return () => window.clearInterval(timer);
    }
    if (!sessionId) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, 4000);
    return () => window.clearInterval(timer);
  }, [active, open, sessionId, refresh]);

  const toggleAcceleration = useCallback((enabled: boolean) => {
    if (busy) return;
    const seq = ++seqRef.current;
    setBusy(true);
    setError("");
    void pluginCommand<MediaAccelerationStatus>("media.acceleration.set", {
      enabled,
      ...(sessionId ? { sessionId, version } : {}),
    })
      .then((next) => {
        if (mountedRef.current && seq === seqRef.current) setStatus(next);
      })
      .catch((failure) => {
        if (mountedRef.current && seq === seqRef.current) setError(pluginError(failure));
      })
      .finally(() => {
        if (mountedRef.current) setBusy(false);
      });
  }, [busy, sessionId, version]);

  const toggleMultiNode = useCallback((enabled: boolean) => {
    if (busy) return;
    setBusy(true);
    setError("");
    void (async () => {
      const cfg = await pluginCommand<ProxyConfig>("proxy.get");
      await pluginCommand<ProxyConfig>("proxy.set", {
        source: cfg.source,
        policy: cfg.policy,
        url: cfg.source === "custom" ? cfg.url : "",
        multiNodeMedia: enabled,
      });
      await refresh();
    })()
      .catch((failure) => {
        if (mountedRef.current) setError(pluginError(failure));
      })
      .finally(() => {
        if (mountedRef.current) setBusy(false);
      });
  }, [busy, refresh]);

  return { status, busy, error, toggleAcceleration, toggleMultiNode };
}

export function MediaAccelerationPanel({
  controller,
  onOpenProxy,
}: {
  controller: MediaAccelerationController;
  onOpenProxy?: () => void;
}) {
  const { status, busy, error, toggleAcceleration, toggleMultiNode } = controller;
  const isActive = !!status?.active;
  const multiReady = !!status?.multiNode.ready;
  const multiState = status?.multiNode.state ?? "unavailable";

  return (
    <div className="player-accel-panel">
      <div className="player-accel-summary">
        <span className={`player-accel-mode ${isActive ? "is-active" : status?.enabled ? "" : "is-off"}`}>
          {status ? MODE_LABELS[status.mode] : "检测中"}
        </span>
        {isActive && (
          <span className="player-accel-workers tabular-nums">
            {status!.activeWorkers > 0 ? `${status!.activeWorkers} 路` : "就绪"}
          </span>
        )}
      </div>
      {!isActive && status?.reason && (
        <div className="player-accel-note">{status.reason}</div>
      )}
      <div className="player-accel-row">
        <span>多连接加速</span>
        <Toggle
          on={status?.enabled ?? true}
          disabled={busy || !status}
          label="多连接加速"
          onChange={toggleAcceleration}
        />
      </div>
      <div className="player-accel-row">
        <div className="player-accel-row-label">
          <span>多节点并发分片</span>
          <span className={`player-accel-chip ${multiState === "active" ? "is-active" : multiState === "fallback" ? "is-warn" : ""}`}>
            {multiNodeText(status)}
          </span>
        </div>
        <Toggle
          on={!!status?.multiNode.enabled}
          disabled={busy || !multiReady}
          label="多节点并发分片"
          onChange={toggleMultiNode}
        />
      </div>
      {!multiReady && onOpenProxy && (
        <button type="button" className="player-accel-link" onClick={onOpenProxy}>
          前往代理设置
        </button>
      )}
      {error && <div className="player-accel-error" role="alert">{error}</div>}
    </div>
  );
}

export function MediaAccelerationButton({
  controller,
  open,
  onOpenChange,
  onOpenProxy,
  isTv,
}: {
  controller: MediaAccelerationController;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onOpenProxy: () => void;
  isTv: boolean;
}) {
  const slotRef = useRef<HTMLDivElement>(null);
  const { status } = controller;
  const label = badgeLabel(status);
  const isActive = !!status?.active;
  const isFallback = status?.multiNode.state === "fallback";
  const aria = !status
    ? "多连接加速：检测中"
    : status.active
      ? `多连接加速：${MODE_LABELS[status.mode]}`
      : status.enabled
        ? `多连接加速：单连接${status.reason ? `（${status.reason}）` : ""}`
        : "多连接加速：已关闭";

  useEffect(() => {
    if (!open) return;
    const unregister = registerBackHandler(() => {
      onOpenChange(false);
      return true;
    }, 20);
    const onPointerDown = (e: PointerEvent) => {
      if (!slotRef.current?.contains(e.target as Node)) onOpenChange(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onOpenChange(false);
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      unregister();
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, onOpenChange]);

  return (
    <div ref={slotRef} className="player-accel-slot">
      <button
        type="button"
        className={`player-control player-accel-btn ${isActive ? "is-active" : isFallback ? "is-warn" : ""}`}
        aria-label={aria}
        aria-expanded={open}
        title={aria}
        onClick={() => onOpenChange(!open)}
      >
        <IBoltF size={14} />
        <span>{label}</span>
      </button>
      {open && (
        <div
          className="player-accel-popover"
          data-theme="dark"
          role="dialog"
          aria-label="多连接加速"
          data-tv-modal={isTv ? true : undefined}
        >
          <div className="player-accel-popover-title">多连接加速</div>
          <MediaAccelerationPanel controller={controller} onOpenProxy={onOpenProxy} />
        </div>
      )}
    </div>
  );
}

export function MediaAccelerationIconButton({
  controller,
  size = 20,
  className = "",
  onClick,
}: {
  controller: MediaAccelerationController;
  size?: number;
  className?: string;
  onClick: () => void;
}) {
  const { status } = controller;
  const isActive = !!status?.active;
  const isFallback = status?.multiNode.state === "fallback";
  const label = !status
    ? "多连接加速：检测中"
    : isActive
      ? `多连接加速：${MODE_LABELS[status.mode]}`
      : status.enabled
        ? "多连接加速：单连接"
        : "多连接加速：已关闭";

  return (
    <button
      type="button"
      className={`player-accel-icon-btn ${isActive ? "is-active" : isFallback ? "is-warn" : ""} ${className}`}
      aria-label={label}
      title={label}
      onClick={onClick}
    >
      <IBoltF size={size} />
      {(isActive || isFallback) && <span className={`player-accel-dot ${isFallback && !isActive ? "is-warn" : ""}`} aria-hidden="true" />}
    </button>
  );
}
