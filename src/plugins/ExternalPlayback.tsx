import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "../components/ui";
import { pluginError, type ExternalMedia } from "./client";

export default function ExternalPlayback({ target, onCancel, onOpened }: {
  target: ExternalMedia;
  onCancel: () => void;
  onOpened: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [opened, setOpened] = useState(false);
  const [message, setMessage] = useState("");
  const opening = useRef(false);
  const open = async () => {
    if (opening.current || opened) return;
    if (target.expiresAt && target.expiresAt <= Date.now()) {
      setMessage("地址已过期，请刷新播放后再打开。");
      return;
    }
    opening.current = true;
    setBusy(true);
    setMessage("");
    try {
      await invoke("open_external_media", { url: target.url, expiresAt: target.expiresAt ?? undefined });
      setOpened(true);
      setMessage("已交给系统打开。");
      onOpened();
    } catch (failure) {
      setMessage(pluginError(failure));
    } finally {
      opening.current = false;
      setBusy(false);
    }
  };
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(target.url);
      setMessage("地址已复制。");
    } catch {
      setMessage("无法复制地址，可以手动选中并复制。");
    }
  };
  return <section className="hpp-notice max-h-[50vh] overflow-y-auto" aria-label="外部播放确认">
    <p>在外部应用打开{target.app ? ` · ${target.app}` : ""}</p>
    <p className="break-all select-text">{target.url}</p>
    <div className="flex flex-wrap gap-2 mt-2">
      <Button variant="primary" size="sm" disabled={busy || opened} onClick={() => void open()}>{busy ? "正在打开…" : "确认打开"}</Button>
      <Button size="sm" disabled={busy} onClick={() => void copy()}>复制地址</Button>
      <Button size="sm" disabled={busy} onClick={onCancel}>{opened ? "关闭" : "取消"}</Button>
    </div>
    {message && <p role="status">{message}</p>}
  </section>;
}
