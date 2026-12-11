import { useEffect, useLayoutEffect, useRef, useState, type ComponentProps } from "react";
import defaultCover from "../assets/default-cover.jpg";
import "./CoverImage.css";

type CoverImageProps = Pick<ComponentProps<"img">, "src" | "className" | "loading"> & {
  pending?: boolean;
};

const LOCAL_PROXY_URL = /^(?:https?:\/\/127\.0\.0\.1:|hg:)/i;

export default function CoverImage({ src, className, loading, pending = false }: CoverImageProps) {
  const [resolved, setResolved] = useState<{ src: string; outcome: "loaded" | "failed" } | null>(null);
  const [retry, setRetry] = useState<{ base: string; count: number }>({ base: "", count: 0 });
  const imgRef = useRef<HTMLImageElement>(null);

  const normalizedSrc = src || undefined;
  const retryCount = normalizedSrc && retry.base === normalizedSrc ? retry.count : 0;
  const retrySrc = normalizedSrc && retryCount > 0 && LOCAL_PROXY_URL.test(normalizedSrc)
    ? `${normalizedSrc}${normalizedSrc.includes("?") ? "&" : "?"}r=${retryCount}`
    : normalizedSrc;
  const outcome = retrySrc && resolved?.src === retrySrc ? resolved.outcome : null;
  const state = retrySrc
    ? (outcome === "loaded" ? "loaded" : outcome === "failed" ? "fallback" : "loading")
    : (pending ? "loading" : "fallback");
  const renderedSrc = state === "fallback" ? defaultCover : retrySrc;
  const imageKey = state === "fallback"
    ? "fallback"
    : (retrySrc ? `${retrySrc}#${retryCount}` : "pending");

  const failedRef = useRef(false);
  failedRef.current = outcome === "failed";

  useEffect(() => {
    const retryIfFailed = () => {
      if (!failedRef.current || !normalizedSrc) return;
      setResolved(null);
      setRetry(prev => ({
        base: normalizedSrc,
        count: (prev.base === normalizedSrc ? prev.count : 0) + 1,
      }));
    };
    window.addEventListener("hpp.proxy.changed", retryIfFailed);
    window.addEventListener("hpp.changed", retryIfFailed);
    window.addEventListener("online", retryIfFailed);
    return () => {
      window.removeEventListener("hpp.proxy.changed", retryIfFailed);
      window.removeEventListener("hpp.changed", retryIfFailed);
      window.removeEventListener("online", retryIfFailed);
    };
  }, [normalizedSrc]);

  useLayoutEffect(() => {
    const img = imgRef.current;
    if (!retrySrc || !img || !img.complete || img.naturalWidth <= 0) return;
    setResolved(prev => prev?.src === retrySrc && prev.outcome === "loaded"
      ? prev
      : { src: retrySrc, outcome: "loaded" });
  }, [retrySrc]);

  return <img
    key={imageKey}
    ref={imgRef}
    src={renderedSrc}
    alt=""
    className={className ? `hg-cover-image ${className}` : "hg-cover-image"}
    loading={loading}
    data-cover-state={state}
    onLoad={retrySrc && state !== "fallback"
      ? () => setResolved({ src: retrySrc, outcome: "loaded" })
      : undefined}
    onError={retrySrc && state !== "fallback"
      ? () => setResolved({ src: retrySrc, outcome: "failed" })
      : undefined}
  />;
}
