import { invoke } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { registerBackHandler } from "../back";
import { fmtTime } from "../format";
import { useHost } from "../plugins/HostContext";
import type { Episode, MediaDetail, Page } from "../plugins/protocol";
import { usePluginRequests } from "../plugins/usePluginRequests";
import type { TvViewing } from "./tvActions";
import { sameHandoff, type ActivePlaybackHandoff, type HandoffKey, type HandoffStart,
  type PlaybackHandoffEvent, type PlaybackHandoffTarget } from "./playbackHandoff";

type Attempt = {
  key: HandoffKey;
  opened: boolean;
  reporting: boolean;
};
type Prompt = {
  proceed: () => void;
  dismiss: () => void;
  title: string;
  subtitle: string;
};

export function usePlaybackHandoffReceiver({ readViewing, open, close, blocked }: {
  readViewing: () => TvViewing | null;
  open: (start: HandoffStart) => void;
  close: (key: HandoffKey) => void;
  blocked: boolean;
}) {
  const host = useHost();
  const request = usePluginRequests();
  const latest = useRef({ host, readViewing, open, close, blocked });
  latest.current = { host, readViewing, open, close, blocked };
  const attempt = useRef<Attempt | null>(null);
  const [prompt, setPrompt] = useState<Prompt | null>(null);
  const [error, setError] = useState("");
  const cancelButton = useRef<HTMLButtonElement>(null);
  const confirmation = useRef<HTMLDivElement>(null);

  function clear(current: Attempt, rollback: boolean) {
    if (attempt.current !== current) return;
    request.cancelAll();
    attempt.current = null;
    setPrompt(null);
    if (rollback && current.opened) latest.current.close(current.key);
  }

  function active(snapshot: ActivePlaybackHandoff | null) {
    const pending = attempt.current;
    if (pending && !pending.reporting && !sameHandoff(pending.key, snapshot)) clear(pending, true);
  }

  function update(current: Attempt, event: PlaybackHandoffEvent) {
    return invoke<boolean>("tv_remote_handoff_update", { ...current.key, event });
  }

  function report(key: HandoffKey, event: PlaybackHandoffEvent, keepView = false) {
    const current = attempt.current;
    if (!current || !sameHandoff(current.key, key) || current.reporting) return;
    current.reporting = true;
    void update(current, event)
      .then(accepted => clear(current, !keepView && (!accepted || event.kind === "cancel")))
      .catch(() => {
        clear(current, !keepView);
        setError("电视无法确认接力状态。");
      });
  }

  const locallyBlocked = () => latest.current.blocked || Array.from(document.querySelectorAll(
    "[data-tv-modal][data-tv-local], [data-route-surface][data-tv-local]",
  )).some(element => element !== confirmation.current);
  function accept(key: HandoffKey, target: PlaybackHandoffTarget) {
    const current: Attempt = { key, opened: false, reporting: false };
    if (attempt.current) clear(attempt.current, true);
    attempt.current = current;
    setError("");
    const fail = (reason: Extract<PlaybackHandoffEvent, {kind: "fail"}>["reason"]) => report(key, { kind: "fail", reason });
    void (async () => {
      if (locallyBlocked()) return fail("busy");
      const source = latest.current.host.discoverySources.find(p => p.meta.id === target.pluginId);
      if (!source?.methods.includes("media.getDetail")) {
        return fail(latest.current.host.plugins.some(p => p.meta.id === target.pluginId) ? "sourceUnavailable" : "sourceMissing");
      }
      const args = { id: target.mediaId };
      const detail = await request<MediaDetail>("call", { id: source.meta.id, method: "media.getDetail", args });
      if (attempt.current !== current) return;
      let list = detail.playlists.find(p => p.id === target.playlistId);
      const seen = new Set<string>();
      while (list?.next && !list.episodes.some(ep => ep.id === target.episodeId)
        && !seen.has(list.next) && source.methods.includes("media.listEpisodes")) {
        seen.add(list.next);
        const page = await request<Page<Episode>>("call", { id: source.meta.id, method: "media.listEpisodes",
          args: { mediaId: target.mediaId, playlistId: target.playlistId, cursor: list.next, limit: 100 } });
        if (attempt.current !== current) return;
        const ids = new Set(list.episodes.map(ep => ep.id));
        list = { ...list, next: page.next, episodes: [...list.episodes, ...page.items.filter(ep => !ids.has(ep.id))] };
      }
      const episode = list?.episodes.find(ep => ep.id === target.episodeId);
      if (detail.id !== target.mediaId || !list || !episode || episode.locked) return fail("episodeUnavailable");
      const locatedList = list;
      const viewing = latest.current.readViewing();
      const sourceStillAvailable = () => latest.current.host.discoverySources.some(
        p => p.meta.id === source.meta.id && p.revision === source.revision,
      );
      const start = async () => {
        if (attempt.current !== current || current.reporting || current.opened) return;
        setPrompt(null);
        if (!sourceStillAvailable()) return fail("sourceUnavailable");
        if (locallyBlocked() || latest.current.readViewing()?.id !== viewing?.id) return fail("busy");
        if (!await update(current, { kind: "start" })) return clear(current, true);
        if (attempt.current !== current || current.reporting) return;
        if (!sourceStillAvailable()) return fail("sourceUnavailable");
        if (locallyBlocked() || latest.current.readViewing()?.id !== viewing?.id) return fail("busy");
        await viewing?.suspend();
        if (attempt.current !== current || current.reporting) return;
        if (!sourceStillAvailable()) return fail("sourceUnavailable");
        if (locallyBlocked() || latest.current.readViewing()?.id !== viewing?.id) return fail("busy");
        current.opened = true;
        latest.current.open({ kind: "handoff", key, target, episode, pluginRevision: source.revision,
          detail: { ...detail, playlists: detail.playlists.map(p => p.id === locatedList.id ? locatedList : p) } });
      };
      if (locallyBlocked()) return fail("busy");
      if (viewing) {
        if (!await update(current, { kind: "confirm" })) return clear(current, true);
        if (attempt.current !== current) return;
        setPrompt({ title: detail.title, subtitle: `${episode.label || episode.title || `第 ${episode.index} 集`} · ${fmtTime(target.positionSec)}`,
          proceed: () => { void start().catch(() => fail("playbackFailed")); },
          dismiss: () => report(key, { kind: "cancel", reason: "declined" }) });
      } else await start();
    })().catch(cause => {
      if (attempt.current !== current) return;
      const code = typeof cause === "object" && cause && "code" in cause ? cause.code : null;
      fail(code === "AUTH_REQUIRED" ? "loginRequired" : "sourceUnavailable");
    });
    return "电视已收到接力。";
  }

  useLayoutEffect(() => { if (prompt) cancelButton.current?.focus(); }, [prompt]);
  useEffect(() => {
    if (prompt) return registerBackHandler(() => { prompt.dismiss(); return true; }, 90);
  }, [prompt]);

  return { active, accept, report, prompt: <>
    {prompt && <div ref={confirmation} className="fixed inset-0 z-[60] grid place-items-center bg-black/70" data-tv-modal data-tv-local>
      <section className="w-full max-w-lg rounded-2xl border border-border bg-bg p-6 text-on" role="alertdialog" aria-modal="true" aria-label="在电视上继续看">
        <h2 className="text-xl font-semibold">在电视上继续看《{prompt.title}》</h2>
        <p className="mt-2">{prompt.subtitle}</p>
        <div className="mt-6 flex gap-4">
          <button className="hg-chip-strong h-10 px-4" type="button" ref={cancelButton} data-tv-initial onClick={prompt.dismiss}>取消</button>
          <button className="hg-chip-strong h-10 px-4" type="button" onClick={prompt.proceed}>继续播放</button>
        </div>
      </section>
    </div>}
    {error && <p role="status" className="fixed bottom-6 right-6 z-50 rounded bg-bg p-4">{error}</p>}
  </> };
}
