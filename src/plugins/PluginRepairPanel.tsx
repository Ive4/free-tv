import { useEffect, useState } from "react";
import { Button, GlassNativeSelect, SegmentedControl } from "../components/ui";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { Switch } from "../components/liquid-glass/controls/Switch";
import { GlassInput } from "../components/liquid-glass/glass-input";
import { useGlassPreferences } from "../components/liquidGlassSupport";
import { IImage, IRefresh, IRestore, ISparkF, ITrash } from "../icons";
import {
  pluginError,
  type AiPromptResult,
  type ImageRepairRule,
  type InstalledPlugin,
  type RepairApplyResult,
  type RepairPreviewResult,
} from "./client";
import { usePluginRequests } from "./usePluginRequests";

type RuleMode = "rewrite" | "aes" | "headers";

const repairModeLabels: Record<RepairPreviewResult["mode"], string> = {
  "repair-rules": "通用规则修复",
  "code-patch": "源码补丁",
  "full-source": "完整源码",
  "kazumi-rule": "Kazumi 规则",
};

function encodeAesInput(raw: string, validByteLengths: number[]): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^[A-Za-z0-9+/]+={0,2}$/.test(trimmed) && trimmed.length % 4 === 0) {
    try {
      const decoded = atob(trimmed);
      if (validByteLengths.includes(decoded.length)) return trimmed;
    } catch {
      // Treat as UTF-8 text when not valid Base64 of a valid key/IV length.
    }
  }
  const bytes = new TextEncoder().encode(trimmed);
  if (!validByteLengths.includes(bytes.length)) return null;
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

async function copyText(text: string) {
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // Fall back to a hidden textarea when Clipboard API is restricted.
    }
  }
  const area = document.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.select();
  const ok = document.execCommand("copy");
  document.body.removeChild(area);
  if (!ok) throw new Error("剪贴板写入失败，请手动复制");
}

function describeRule(rule: ImageRepairRule): string {
  const parts: string[] = [];
  if (rule.rewriteHost) parts.push(`域名 → ${rule.rewriteHost}`);
  if (rule.aesCbc) parts.push(`AES-CBC (${rule.aesCbc.padding || "pkcs7"})`);
  if (rule.stripReferer) parts.push("移除 Referer");
  const headerKeys = Object.keys(rule.headers || {});
  if (headerKeys.length) parts.push(`请求头 ${headerKeys.join(", ")}`);
  return parts.join(" · ");
}

function mergeRule(existing: ImageRepairRule[], nextRule: ImageRepairRule): ImageRepairRule[] {
  const normalized = nextRule.hostPattern.trim().toLowerCase();
  const filtered = existing.filter(rule => rule.hostPattern.toLowerCase() !== normalized);
  return normalized === "*" ? [...filtered, nextRule] : [nextRule, ...filtered];
}

export default function PluginRepairPanel({
  plugin,
  reload,
}: {
  plugin: InstalledPlugin;
  reload: () => Promise<void>;
}) {
  const { theme } = useGlassPreferences();
  const request = usePluginRequests();

  const diagnostics = plugin.imageDiagnostics;
  const rules = plugin.imageRules ?? [];
  const defaultHost = diagnostics?.affectedHosts[0] || "*";
  const siteOrigin = plugin.siteOverride?.url || plugin.endpoint?.url || plugin.siteBaseUrl || "";
  const hasIssues = Boolean(
    plugin.error
      || plugin.detectedSiteChange
      || diagnostics?.recentFailure
      || (plugin.sourceCheck && plugin.sourceCheck.state !== "available"),
  );

  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [problem, setProblem] = useState("");
  const [copiedPrompt, setCopiedPrompt] = useState(false);

  const [showBackfill, setShowBackfill] = useState(false);
  const [repairInput, setRepairInput] = useState("");
  const [preview, setPreview] = useState<RepairPreviewResult | null>(null);
  const [allowDowngrade, setAllowDowngrade] = useState(false);

  const [showImageRules, setShowImageRules] = useState(false);
  const [ruleMode, setRuleMode] = useState<RuleMode>("rewrite");
  const [hostPattern, setHostPattern] = useState(defaultHost);
  const [rewriteHost, setRewriteHost] = useState("");
  const [fallbackOriginal, setFallbackOriginal] = useState(true);
  const [aesKey, setAesKey] = useState("");
  const [aesIv, setAesIv] = useState("");
  const [aesPadding, setAesPadding] = useState<"pkcs7" | "none">("pkcs7");
  const [headerReferer, setHeaderReferer] = useState("");
  const [headerUa, setHeaderUa] = useState("");
  const [stripReferer, setStripReferer] = useState(false);

  useEffect(() => {
    setHostPattern(prev => (prev === "*" && defaultHost !== "*" ? defaultHost : prev));
  }, [defaultHost]);

  const handleCopyPrompt = async () => {
    setBusy(true);
    setError("");
    setNotice("");
    setCopiedPrompt(false);
    try {
      const res = await request<AiPromptResult>("plugin.aiPrompt", {
        id: plugin.meta.id,
        problem: problem.trim() || undefined,
        includeSource: true,
      });
      await copyText(res.prompt);
      setCopiedPrompt(true);
      setNotice(
        res.truncated
          ? "已复制 AI 提示词（源码已截断）"
          : "已复制 AI 提示词",
      );
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy(false);
    }
  };

  const handlePreviewRepair = async () => {
    if (!repairInput.trim() || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await request<RepairPreviewResult>("repair.preview", {
        id: plugin.meta.id,
        input: repairInput,
      });
      setPreview(res);
    } catch (e) {
      setPreview(null);
      setError(pluginError(e));
    } finally {
      setBusy(false);
    }
  };

  const handleApplyRepair = async () => {
    if (!repairInput.trim() || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await request<RepairApplyResult>("repair.apply", {
        id: plugin.meta.id,
        input: repairInput,
        allowDowngrade,
      });
      await reload();
      setNotice(res.summary);
      setRepairInput("");
      setPreview(null);
      setAllowDowngrade(false);
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy(false);
    }
  };

  const saveRules = async (nextRules: ImageRepairRule[], successMessage: string) => {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await request("repair.rules.set", { id: plugin.meta.id, rules: nextRules });
      await reload();
      setNotice(successMessage);
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy(false);
    }
  };

  const handleAddRule = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy) return;
    const pattern = hostPattern.trim() || "*";
    const rule: ImageRepairRule = {
      id: "",
      enabled: true,
      hostPattern: pattern,
      fallbackOriginal,
    };
    if (ruleMode === "rewrite") {
      if (!rewriteHost.trim()) {
        setError("请填写目标明文图床域名");
        return;
      }
      rule.rewriteHost = rewriteHost.trim();
    } else if (ruleMode === "aes") {
      const key = encodeAesInput(aesKey, [16, 24, 32]);
      const iv = encodeAesInput(aesIv, [16]);
      if (!key) {
        setError("AES Key 需为 16/24/32 字节文本或对应的 Base64");
        return;
      }
      if (!iv) {
        setError("AES IV 需为 16 字节文本或对应的 Base64");
        return;
      }
      rule.aesCbc = { key, iv, padding: aesPadding };
    } else {
      const headers: Record<string, string> = {};
      if (headerReferer.trim()) headers.Referer = headerReferer.trim();
      if (headerUa.trim()) headers["User-Agent"] = headerUa.trim();
      if (Object.keys(headers).length) rule.headers = headers;
      rule.stripReferer = stripReferer;
      if (!rule.headers && !rule.stripReferer) {
        setError("请填写要覆写的请求头或开启移除 Referer");
        return;
      }
    }
    await saveRules(mergeRule(rules, rule), `已应用图片规则（${pattern}）`);
  };

  const handleQuickReferer = async (mode: "site" | "strip") => {
    const pattern = hostPattern.trim() || defaultHost;
    const rule: ImageRepairRule = mode === "site"
      ? {
        id: "",
        enabled: true,
        hostPattern: pattern,
        headers: { Referer: siteOrigin.endsWith("/") ? siteOrigin : `${siteOrigin}/` },
        stripReferer: false,
        fallbackOriginal: true,
      }
      : {
        id: "",
        enabled: true,
        hostPattern: pattern,
        stripReferer: true,
        fallbackOriginal: true,
      };
    await saveRules(
      mergeRule(rules, rule),
      mode === "site" ? `已补齐站点 Referer（${pattern}）` : `已移除 Referer（${pattern}）`,
    );
  };

  const handleClearDiagnostics = async () => {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await request("repair.diagnostics.clear", { id: plugin.meta.id });
      await reload();
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy(false);
    }
  };

  const handleClearRules = async () => {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await request("repair.rules.clear", { id: plugin.meta.id });
      await reload();
      setNotice("已清空图片规则");
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy(false);
    }
  };

  const latestSample = diagnostics?.samples[0];

  return (
    <section className="plugin-repair-section" aria-label="问题定位与修复">
      <div className="plugin-site-header">
        <h3>问题定位与修复</h3>
        {diagnostics?.recentFailure && (
          <span className="source-check-label" data-state="review">图片异常</span>
        )}
        {rules.length > 0 && (
          <span className="source-type-label">规则 {rules.length}</span>
        )}
      </div>

      {diagnostics && diagnostics.failCount > 0 && (
        <div className="plugin-repair-diagnostics" role="status">
          <div>
            <strong>{diagnostics.summary || "图片加载存在异常"}</strong>
            <p>
              成功 {diagnostics.okCount} / 失败 {diagnostics.failCount}
              {latestSample?.host ? ` · ${latestSample.host}` : ""}
              {latestSample?.status ? ` · HTTP ${latestSample.status}` : ""}
              {latestSample?.contentType ? ` · ${latestSample.contentType}` : ""}
            </p>
          </div>
          <Button size="sm" disabled={busy} onClick={() => void handleClearDiagnostics()}>
            清除记录
          </Button>
        </div>
      )}

      <div className="plugin-repair-prompt-bar">
        <GlassInput
          size="sm"
          className="plugin-repair-problem-input"
          aria-label="补充现象（可选）"
          placeholder="补充现象（可选，如：封面无法加载）"
          value={problem}
          maxLength={300}
          disabled={busy}
          onValueChange={setProblem}
        />
        <div className="plugin-repair-actions">
          <Button
            size="sm"
            variant={hasIssues ? "primary" : "secondary"}
            disabled={busy}
            onClick={() => void handleCopyPrompt()}
          >
            <IRestore size={15} />
            {copiedPrompt ? "已复制" : "复制 AI 提示词"}
          </Button>
          <Button
            size="sm"
            aria-expanded={showBackfill}
            onClick={() => setShowBackfill(open => !open)}
          >
            <ISparkF size={15} />
            回填修复
          </Button>
          <Button
            size="sm"
            aria-expanded={showImageRules}
            onClick={() => setShowImageRules(open => !open)}
          >
            <IImage size={15} />
            通用图片规则
          </Button>
        </div>
      </div>

      {showBackfill && (
        <div className="plugin-repair-drawer">
          <textarea
            className="plugin-repair-textarea"
            aria-label="AI 修复方案或源码"
            placeholder="粘贴 AI 返回的完整回复、freetv-repair / freetv-patch JSON 或完整插件代码"
            value={repairInput}
            disabled={busy}
            rows={5}
            onChange={event => {
              setRepairInput(event.target.value);
              setPreview(null);
            }}
          />
          <div className="plugin-repair-actions">
            <Button
              size="sm"
              disabled={busy || !repairInput.trim()}
              onClick={() => void handlePreviewRepair()}
            >
              解析预览
            </Button>
            <Button
              variant="primary"
              size="sm"
              disabled={busy || !repairInput.trim()}
              onClick={() => void handleApplyRepair()}
            >
              应用修复
            </Button>
            {plugin.canRestore && (
              <Button
                size="sm"
                disabled={busy}
                onClick={async () => {
                  setBusy(true);
                  setError("");
                  setNotice("");
                  try {
                    await request("restore", { id: plugin.meta.id });
                    await reload();
                    setNotice("已恢复上一可用版本");
                  } catch (e) {
                    setError(pluginError(e));
                  } finally {
                    setBusy(false);
                  }
                }}
              >
                <IRefresh size={14} />
                恢复上一版本
              </Button>
            )}
          </div>
          {preview && (
            <div className="plugin-repair-preview" role="status">
              <strong>
                {repairModeLabels[preview.mode]}
                {preview.newVersion ? ` · v${preview.newVersion}` : ""}
              </strong>
              <ul>
                {preview.changes.map((change, index) => (
                  <li key={index}>{change}</li>
                ))}
              </ul>
              {preview.warnings?.map((warning, index) => (
                <p key={index} className="plugin-repair-warning">{warning}</p>
              ))}
              {preview.needsDowngradeConfirm && (
                <label className="plugin-repair-downgrade">
                  <Checkbox
                    size="sm"
                    theme={theme}
                    checked={allowDowngrade}
                    disabled={busy}
                    onChange={setAllowDowngrade}
                  />
                  <span>允许降级版本</span>
                </label>
              )}
            </div>
          )}
        </div>
      )}

      {showImageRules && (
        <form className="plugin-repair-drawer" onSubmit={event => void handleAddRule(event)}>
          <div className="plugin-repair-quick">
            {siteOrigin && (
              <Button size="sm" disabled={busy} onClick={() => void handleQuickReferer("site")}>
                补齐站点 Referer
              </Button>
            )}
            <Button size="sm" disabled={busy} onClick={() => void handleQuickReferer("strip")}>
              移除 Referer
            </Button>
          </div>
          <SegmentedControl
            label="图片规则类型"
            value={ruleMode}
            disabled={busy}
            onChange={setRuleMode}
            options={[
              { value: "rewrite", label: "域名替换" },
              { value: "aes", label: "AES-CBC 解密" },
              { value: "headers", label: "请求头覆写" },
            ]}
          />
          <GlassInput
            size="sm"
            aria-label="匹配图片域名"
            placeholder="匹配图片域名（如 pic.example 或 *）"
            value={hostPattern}
            disabled={busy}
            onValueChange={setHostPattern}
          />
          {ruleMode === "rewrite" && (
            <>
              <GlassInput
                size="sm"
                aria-label="目标明文图床地址"
                placeholder="目标明文图床（如 https://plain.example）"
                value={rewriteHost}
                disabled={busy}
                onValueChange={setRewriteHost}
              />
              <div className="plugin-site-auto">
                <span>失败时回退原地址</span>
                <Switch
                  size="sm"
                  theme={theme}
                  color="#30d158"
                  checked={fallbackOriginal}
                  ariaLabel="失败时回退原地址"
                  disabled={busy}
                  onChange={setFallbackOriginal}
                />
              </div>
            </>
          )}
          {ruleMode === "aes" && (
            <>
              <GlassInput
                size="sm"
                aria-label="AES Key"
                placeholder="Key（16/24/32 字节文本或 Base64）"
                value={aesKey}
                disabled={busy}
                onValueChange={setAesKey}
              />
              <GlassInput
                size="sm"
                aria-label="AES IV"
                placeholder="IV（16 字节文本或 Base64）"
                value={aesIv}
                disabled={busy}
                onValueChange={setAesIv}
              />
              <label className="hpp-setting">
                填充方式
                <GlassNativeSelect
                  value={aesPadding}
                  disabled={busy}
                  onChange={e => setAesPadding(e.target.value as "pkcs7" | "none")}
                >
                  <option value="pkcs7">PKCS7</option>
                  <option value="none">NoPadding</option>
                </GlassNativeSelect>
              </label>
            </>
          )}
          {ruleMode === "headers" && (
            <>
              <GlassInput
                size="sm"
                aria-label="Referer"
                placeholder="Referer（可选）"
                value={headerReferer}
                disabled={busy}
                onValueChange={setHeaderReferer}
              />
              <GlassInput
                size="sm"
                aria-label="User-Agent"
                placeholder="User-Agent（可选）"
                value={headerUa}
                disabled={busy}
                onValueChange={setHeaderUa}
              />
              <div className="plugin-site-auto">
                <span>移除原有 Referer</span>
                <Switch
                  size="sm"
                  theme={theme}
                  color="#30d158"
                  checked={stripReferer}
                  ariaLabel="移除原有 Referer"
                  disabled={busy}
                  onChange={setStripReferer}
                />
              </div>
            </>
          )}
          <div className="plugin-repair-actions">
            <Button variant="primary" size="sm" type="submit" disabled={busy}>
              添加并生效
            </Button>
          </div>
        </form>
      )}

      {rules.length > 0 && (
        <div className="plugin-repair-rules">
          <div className="plugin-repair-rules-head">
            <strong>已配置图片规则</strong>
            <Button size="sm" disabled={busy} onClick={() => void handleClearRules()}>
              清空规则
            </Button>
          </div>
          <ul>
            {rules.map(rule => (
              <li key={rule.id}>
                <div className="plugin-repair-rule-meta">
                  <strong>{rule.hostPattern}</strong>
                  <span>{describeRule(rule)}</span>
                </div>
                <div className="plugin-repair-rule-controls">
                  <Switch
                    size="sm"
                    theme={theme}
                    color="#30d158"
                    checked={rule.enabled}
                    ariaLabel={`启用规则 ${rule.hostPattern}`}
                    disabled={busy}
                    onChange={enabled => {
                      const next = rules.map(item => (item.id === rule.id ? { ...item, enabled } : item));
                      void saveRules(next, enabled ? "已启用图片规则" : "已停用图片规则");
                    }}
                  />
                  <Button
                    size="sm"
                    aria-label={`删除规则 ${rule.hostPattern}`}
                    disabled={busy}
                    onClick={() => {
                      const next = rules.filter(item => item.id !== rule.id);
                      void saveRules(next, "已删除图片规则");
                    }}
                  >
                    <ITrash size={14} />
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        </div>
      )}

      {error && <div className="hpp-error" role="alert">{error}</div>}
      {notice && <p className="hpp-muted" role="status">{notice}</p>}
    </section>
  );
}
