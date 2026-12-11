import { GlassCard } from "./liquid-glass/glass-card";
import { FREETV_MEDIA_OPTICS, FREETV_PANEL_OPTICS, useGlassPreferences } from "./liquidGlassSupport";

export default function LoadingStatus({ children, media = false }: { children: string; media?: boolean }) {
  const { theme } = useGlassPreferences();
  return <GlassCard as="div" role="status" blur={10} tint={media ? 0.62 : (theme === "dark" ? 0.78 : 0.88)} optics={media ? FREETV_MEDIA_OPTICS : FREETV_PANEL_OPTICS} className={`hg-loading-status${media ? " hg-playback-loading" : ""}`}>
    <span className="hg-playback-loading-dots" aria-hidden="true"><span/><span/><span/></span>
    <span>{children}</span>
  </GlassCard>;
}
