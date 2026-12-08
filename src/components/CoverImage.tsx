import { useState, type ComponentProps } from "react";
import defaultCover from "../assets/default-cover.jpg";

type CoverImageProps = Pick<ComponentProps<"img">, "src" | "className" | "loading">;

export default function CoverImage({ src, className, loading }: CoverImageProps) {
  const [failedSrc, setFailedSrc] = useState<string>();
  const cover = src && src !== failedSrc ? src : defaultCover;

  return <img
    src={cover}
    alt=""
    className={className}
    loading={loading}
    onError={cover === defaultCover ? undefined : () => setFailedSrc(cover)}
  />;
}
