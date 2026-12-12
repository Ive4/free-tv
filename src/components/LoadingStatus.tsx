import { GlassCard } from "./liquid-glass/glass-card";
import { FREETV_MEDIA_OPTICS, FREETV_PANEL_OPTICS, useGlassPreferences } from "./liquidGlassSupport";

export function LoadingSpinner({ size = 14, className = "" }: { size?: number; className?: string }) {
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      aria-hidden="true"
      className={className ? `hg-spinner ${className}` : "hg-spinner"}
    >
      <circle cx="12" cy="12" r="9" stroke="currentColor" strokeOpacity="0.22" strokeWidth="2.5" />
      <path d="M12 3a9 9 0 0 1 9 9" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" />
    </svg>
  );
}

export function InlineLoading({ children, size = 14, className = "" }: { children: string; size?: number; className?: string }) {
  return (
    <div role="status" className={className ? `hg-inline-loading ${className}` : "hg-inline-loading"}>
      <LoadingSpinner size={size} />
      <span>{children}</span>
    </div>
  );
}

export default function LoadingStatus({ children, media = false }: { children: string; media?: boolean }) {
  const { theme } = useGlassPreferences();
  return <GlassCard as="div" role="status" blur={10} tint={media ? 0.62 : (theme === "dark" ? 0.78 : 0.88)} optics={media ? FREETV_MEDIA_OPTICS : FREETV_PANEL_OPTICS} className={`hg-loading-status${media ? " hg-playback-loading" : ""}`}>
    <span className="hg-playback-loading-dots" aria-hidden="true"><span/><span/><span/></span>
    <span>{children}</span>
  </GlassCard>;
}
