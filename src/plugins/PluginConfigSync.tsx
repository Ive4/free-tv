import { useEffect, useId, useRef, useState } from "react";
import { Button } from "../components/ui";
import { LoadingSpinner } from "../components/LoadingStatus";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { pluginCommand, pluginError } from "./client";
import { useHost } from "./HostContext";

type Credentials = { url: string; username: string; password: string };
type SyncMode = "merge" | "overwrite";
interface UploadDraft {
  token: string;
  exists: boolean;
  addedGroups: number;
  keptGroups: number;
}
interface DownloadDraft {
  token: string;
  install: { id: string; location: string }[];
  lookup: boolean;
}
interface ApplyResult {
  order?: string[];
  changed: boolean;
  installed: string[];
  failures: { id: string; message: string }[];
  unavailable: string[];
}
type UploadPreview = { mode: SyncMode } & Omit<UploadDraft, "exists">;
const operationLabels = {
  test: "正在测试连接…",
  prepare: "正在准备压缩备份…",
  upload: "正在上传备份…",
  download: "正在拉取备份…",
  apply: "正在应用配置…",
  install: "正在安装插件并应用配置…",
};
const connectionKey = "hpp.webdav.connection";
const nutstoreRoot = "https://dav.jianguoyun.com/dav/";
const defaultDirectory = nutstoreRoot + "HGhub/";

function readCredentials(): Credentials {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(connectionKey) ?? "null");
    if (saved && typeof saved === "object" && "url" in saved && "username" in saved
      && typeof saved.url === "string" && typeof saved.username === "string") {
      return { url: saved.url, username: saved.username, password: "" };
    }
  } catch { /* WebDAV remains usable for this session when local storage is unavailable. */ }
  return { url: defaultDirectory, username: "", password: "" };
}

function discard(token: string) {
  void pluginCommand("sync.discard", { token }).catch(() => {});
}

export default function PluginConfigSync({ busy, setBusy }: { busy: boolean; setBusy: (busy: boolean) => void }) {
  const { prefs, setPluginOrder } = useHost();
  const fieldId = useId();
  const [credentials, setCredentials] = useState(readCredentials);
  const [backupPassword, setBackupPassword] = useState("");
  const [restoring, setRestoring] = useState(true);
  const [connected, setConnected] = useState(false);
  const [mode, setMode] = useState<SyncMode>("merge");
  const [preview, setPreview] = useState<UploadPreview | null>(null);
  const [operation, setOperation] = useState<keyof typeof operationLabels | null>(null);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [failures, setFailures] = useState<ApplyResult["failures"]>([]);
  const [unavailable, setUnavailable] = useState<string[]>([]);
  const mounted = useRef(true);
  const token = useRef<string | null>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const previewTitle = useRef<HTMLHeadingElement>(null);

  useEffect(() => {
    mounted.current = true;
    title.current?.focus();
    return () => {
      mounted.current = false;
      if (token.current) discard(token.current);
    };
  }, []);
  useEffect(() => {
    let active = true;
    void pluginCommand<Credentials | null>("sync.connection").then(saved => {
      if (active && saved) setCredentials(saved);
    }).catch(() => {
      if (active) setNotice("无法读取已保存的连接，请重新输入密码。");
    }).finally(() => {
      if (active) setRestoring(false);
    });
    return () => { active = false; };
  }, []);
  useEffect(() => { if (preview) previewTitle.current?.focus(); }, [preview]);

  function showPreview(next: UploadPreview) {
    if (!mounted.current) {
      discard(next.token);
      return;
    }
    token.current = next.token;
    setPreview(next);
  }

  function clearPreview() {
    token.current = null;
    setPreview(null);
  }

  function discardPreview() {
    if (token.current) discard(token.current);
    clearPreview();
  }

  function cancelPreview() {
    discardPreview();
    title.current?.focus();
  }

  function changeCredential(key: keyof Credentials, value: string) {
    discardPreview();
    setCredentials(old => ({
      ...old,
      password: key === "password" || old[key] === value ? old.password : "",
      [key]: value,
    }));
    setConnected(false);
    if (key === "url") setBackupPassword("");
    setNotice("");
    setError("");
    setFailures([]);
    setUnavailable([]);
  }

  function changeMode(next: SyncMode) {
    discardPreview();
    setMode(next);
    setNotice("");
    setError("");
  }

  async function run(next: keyof typeof operationLabels, work: () => Promise<void>) {
    setBusy(true);
    setOperation(next);
    setNotice("");
    setError("");
    setFailures([]);
    setUnavailable([]);
    try { await work(); }
    catch (e) { setError(pluginError(e)); }
    finally {
      setOperation(null);
      setBusy(false);
    }
  }

  const connection = { ...credentials, url: credentials.url.trim() };
  const usesNutstore = connection.url.startsWith(nutstoreRoot);
  const testConnection = () => run("test", async () => {
    setConnected(false);
    const { saved } = await pluginCommand<{ saved: boolean }>("sync.test", {
      ...connection, createDirectory: connection.url === defaultDirectory,
    });
    setConnected(true);
    setNotice(saved ? "连接成功" : "连接成功。系统无法记住此次 WebDAV 连接。");
  });

  async function upload(draftToken: string) {
    setOperation("upload");
    await pluginCommand("sync.upload", { token: draftToken });
    setNotice("已上传完整插件备份");
  }

  const startUpload = () => run("prepare", async () => {
    const { exists, ...draft } = await pluginCommand<UploadDraft>("sync.upload.prepare", {
      ...connection, backupPassword, order: prefs.order, mode,
    });
    if (exists) {
      showPreview({ mode, ...draft });
    } else {
      await upload(draft.token);
    }
  });

  const download = () => run("download", async () => {
    const previousOrder = prefs.order;
    const draft = await pluginCommand<DownloadDraft>("sync.download", {
      ...connection, backupPassword, order: previousOrder, mode,
    });
    if (!mounted.current) {
      discard(draft.token);
      return;
    }
    setOperation(draft.lookup || draft.install.length ? "install" : "apply");
    const result = await pluginCommand<ApplyResult>("sync.apply", { token: draft.token, order: previousOrder });
    if (result.order) setPluginOrder(previousOrder, result.order);
    setFailures(result.failures);
    setUnavailable(result.unavailable);
    const missed = result.failures.length + result.unavailable.length;
    const updated = result.installed.length ? `已安装 ${result.installed.length} 个插件并应用配置` : result.changed ? "已应用远端插件配置" : "";
    const failed = missed ? `${missed} 个插件未安装` : "";
    setNotice([updated, failed].filter(Boolean).join("，") || "配置已是最新");
  });

  const canTransfer = connected && !busy && !preview;

  return <section id="plugin-config-sync" className="plugin-config-sync" aria-label="WebDAV 同步" data-tv-fill-private>
    <h2 ref={title} tabIndex={-1}>WebDAV 同步</h2>
    <form autoComplete="off" onSubmit={event => { event.preventDefault(); if (!restoring && !busy && !preview && connection.url) void testConnection(); }}>
      <div className="plugin-sync-field">
        <label htmlFor={`${fieldId}-url`}>WebDAV 地址</label>
        <GlassInput id={`${fieldId}-url`} size="sm" className="w-full" type="url" placeholder={defaultDirectory} value={credentials.url} disabled={busy || restoring} required
          onValueChange={value => changeCredential("url", value)}/>
      </div>
      <div className="plugin-sync-field">
        <label htmlFor={`${fieldId}-user`}>{usesNutstore ? "坚果云账号邮箱" : "WebDAV 账号"}</label>
        <GlassInput id={`${fieldId}-user`} size="sm" className="w-full" type={usesNutstore ? "email" : "text"} value={credentials.username}
          disabled={busy || restoring} required={usesNutstore} onValueChange={value => changeCredential("username", value)}/>
      </div>
      <div className="plugin-sync-field">
        <label htmlFor={`${fieldId}-pass`}>{usesNutstore ? "坚果云第三方应用密码" : "WebDAV 密码"}</label>
        <GlassInput id={`${fieldId}-pass`} size="sm" className="w-full" type="password" value={credentials.password}
          disabled={busy || restoring} required={usesNutstore} onValueChange={value => changeCredential("password", value)}/>
      </div>
      <div className="plugin-sync-field">
        <label htmlFor={`${fieldId}-backup`}>备份密码</label>
        <GlassInput id={`${fieldId}-backup`} size="sm" className="w-full" type="password" autoComplete="off" value={backupPassword} disabled={busy || !!preview}
          aria-describedby="plugin-backup-password-description"
          onValueChange={value => { setBackupPassword(value); setError(""); }}/>
      </div>
      <p id="plugin-backup-password-description">上传完整备份需要设置密码。其他设备恢复时输入同一密码。</p>
      <fieldset className="hpp-import-type plugin-sync-mode" disabled={busy} aria-describedby="plugin-sync-mode-description">
        <legend>同步方式</legend>
        <label><input type="radio" name="webdav-sync-mode" value="merge" checked={mode === "merge"} onChange={() => changeMode("merge")}/>合并</label>
        <label><input type="radio" name="webdav-sync-mode" value="overwrite" checked={mode === "overwrite"} onChange={() => changeMode("overwrite")}/>覆盖</label>
        <p id="plugin-sync-mode-description">{mode === "merge"
          ? "保留两端独有的配置。同一项上传时以本机为准，应用拉取结果时以远端为准。"
          : "上传会替换远端备份。应用拉取结果会覆盖本机匹配的配置，并移除备份未包含的可同步订阅。"}</p>
      </fieldset>
      <div className="hpp-distribution-buttons">
        <Button size="sm" type="submit" loading={operation === "test"} disabled={restoring || busy || !!preview || !connection.url}>测试连接</Button>
        <Button size="sm" loading={operation === "prepare" || (operation === "upload" && !preview)} disabled={!canTransfer || !backupPassword} onClick={() => void startUpload()}>上传完整备份</Button>
        <Button variant="primary" size="sm" loading={operation === "download" || operation === "apply" || operation === "install"} disabled={!canTransfer} onClick={() => void download()}>拉取并同步到本机</Button>
      </div>
    </form>
    {error && <p className="hpp-error" role="alert">{error}</p>}
    <p role="status" className={restoring || operation ? "hg-inline-loading" : undefined}>{(restoring || operation) && <LoadingSpinner size={14}/>}<span>{restoring ? "正在读取 WebDAV 连接…" : operation ? operationLabels[operation] : notice || (connected ? "连接成功" : error ? "" : "待测试连接")}</span></p>
    {(failures.length > 0 || unavailable.length > 0) && <details className="plugin-sync-preview">
      <summary>未安装的插件</summary>
      <ul>
        {failures.map(({ id, message }) => <li key={id}>{id} · {message}</li>)}
        {unavailable.map(id => <li key={id}>{id} · 备份中无可用下载地址</li>)}
      </ul>
      {unavailable.length > 0 && <p>可在原设备用新版重新上传，或在本机手动导入。</p>}
    </details>}
    {preview && <div className="plugin-sync-preview">
      <h3 ref={previewTitle} tabIndex={-1}>{preview.mode === "merge" ? "合并到远端" : "覆盖远端配置"}</h3>
      <p>{preview.mode === "merge" ? "将本机插件配置合并到远端备份。同一项以本机为准。"
        : "用刚刚准备的本机插件配置替换 WebDAV 备份。远端独有的插件组将从备份中移除。"}</p>
      {preview.mode === "merge" && preview.addedGroups + preview.keptGroups > 0 && <ul>
        {preview.addedGroups > 0 && <li>新增 {preview.addedGroups} 个本机插件组</li>}
        {preview.keptGroups > 0 && <li>保留 {preview.keptGroups} 个远端独有插件组</li>}
      </ul>}
      <div className="hpp-distribution-buttons">
        <Button variant="primary" size="sm" loading={operation === "upload"} disabled={busy} onClick={() => {
          clearPreview();
          void run("upload", () => upload(preview.token));
        }}>确认上传</Button>
        <Button size="sm" disabled={busy} onClick={cancelPreview}>取消</Button>
      </div>
    </div>}
    <details>
      <summary>同步范围</summary>
      <p>原始插件文件、全部插件设置、选中的线路、插件开关、分组、顺序和远程订阅。拉取时会自动安装缺失的插件。</p>
    </details>
  </section>;
}
