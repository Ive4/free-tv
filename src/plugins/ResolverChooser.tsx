import { useState } from "react";
import { Button } from "../components/ui";
import { Checkbox } from "../components/liquid-glass/controls/Checkbox";
import { useGlassPreferences } from "../components/liquidGlassSupport";
import { pluginCommand, pluginError, type ResolverRoute } from "./client";

/** Only the host-derived hostname is shown and saved; playback page URLs stay in the host. */
export default function ResolverChooser({ route, busy, select }: {
  route: ResolverRoute; busy: boolean; select: (id: string, host: string) => Promise<ResolverRoute | undefined>;
}) {
  const { theme } = useGlassPreferences();
  const [remember, setRemember] = useState(false), [savingId, setSavingId] = useState<string | null>(null), [message, setMessage] = useState("");
  const saving = savingId !== null;
  if (route.forced) return null;
  const choose = async (id: string) => {
    setSavingId(id); setMessage("");
    try {
      const result = await select(id, route.host);
      if (remember && result?.host === route.host && result.selectedId === id && !result.forced) {
        await pluginCommand("resolver.preferences.set", { host: result.host, pluginId: id });
        setMessage("已记住这个站点的解析器");
      }
    } catch (error) { setMessage(`无法保存解析器偏好：${pluginError(error)}`); }
    finally { setSavingId(null); }
  };
  return <section className="hpp-resolver-choice" aria-label="解析器选择"><h3>解析器 · {route.host}</h3>
    {route.resolvers.length ? <><Checkbox size="sm" theme={theme} className="hpp-check" ariaLabel="记住这个站点的选择" label="记住这个站点的选择" checked={remember} disabled={busy || saving} onChange={setRemember}/>
      <div className="hpp-source-tabs">{route.resolvers.map(resolver => <Button size="sm" key={resolver.id} loading={savingId === resolver.id} disabled={busy || saving} variant={resolver.id === route.selectedId ? "primary" : "secondary"} className={resolver.id === route.selectedId ? "selected" : ""} onClick={() => void choose(resolver.id)}>使用解析器 · {resolver.name}</Button>)}</div></>
      : <p className="hpp-muted">该来源需要安装解析器。请前往插件中心导入。</p>}
    {message && <p role="status">{message}</p>}
  </section>;
}
