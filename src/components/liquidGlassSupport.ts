import { useEffect, useLayoutEffect, useState } from "react";
import { useStore } from "../store";
import { getGlassEngine, setGlassTempo } from "./liquid-glass/engine";
import type { GlassOptics } from "./liquid-glass/glass-layer";

const REDUCED_TRANSPARENCY_QUERY = "(prefers-reduced-transparency: reduce)";

if (typeof document !== "undefined") {
  document.documentElement.dataset.glassDisabled = "true";
}

export function hasWebGL2Glass() {
  return getGlassEngine() !== null;
}

export function useGlassPreferences() {
  const store = useStore();
  const [reducedTransparency, setReducedTransparency] = useState(() =>
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia(REDUCED_TRANSPARENCY_QUERY).matches
      : false,
  );

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const media = window.matchMedia(REDUCED_TRANSPARENCY_QUERY);
    const sync = () => setReducedTransparency(media.matches);
    sync();
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", sync);
      return () => media.removeEventListener("change", sync);
    }
    media.addListener(sync);
    return () => media.removeListener(sync);
  }, []);

  const isTv = store?.isTv ?? false;
  const motionLevel = store?.motionLevel ?? "medium";
  const motionOff = motionLevel === "off";
  const tempo = motionLevel === "high" ? "default" : "quick";
  const theme: "dark" | "light" = store?.theme
    ?? (typeof document !== "undefined" && document.documentElement.classList.contains("theme-light") ? "light" : "dark");

  return {
    reducedTransparency,
    isTv,
    glassEnabled: false,
    motionOff,
    tempo,
    theme,
  } as const;
}

export function useSyncGlassGlobals() {
  const { tempo, motionOff, glassEnabled } = useGlassPreferences();
  useEffect(() => {
    setGlassTempo(tempo);
  }, [tempo]);
  useLayoutEffect(() => {
    document.documentElement.dataset.motionOff = String(motionOff);
    return () => {
      delete document.documentElement.dataset.motionOff;
    };
  }, [motionOff]);
  useLayoutEffect(() => {
    document.documentElement.dataset.glassDisabled = String(!glassEnabled);
    return () => {
      delete document.documentElement.dataset.glassDisabled;
    };
  }, [glassEnabled]);
}

export const FREETV_PANEL_OPTICS: GlassOptics = {
  bendMode: "radial",
  bendDepth: 0.55,
  bendCurve: 12,
  refraction: 0.72,
  dispersion: 0,
  magnify: 0,
  frostMix: 1,
  frostEdge: 1,
  saturation: 1.35,
  light: 0,
  cursorLight: false,
  shadow: 0,
  borderColor: "#000000",
  borderAlpha: 0.08,
  borderWidth: 0.9,
  outlineColor: "#000000",
  outlineAlpha: 0.04,
  outlineWidth: 0.1,
  dark: {
    tintColor: "#242426",
    tint: 0.78,
    borderColor: "#ffffff",
    borderAlpha: 0.22,
    outlineColor: "#000000",
    outlineAlpha: 0.18,
  },
};

export const FREETV_DIALOG_OPTICS: GlassOptics = {
  bendMode: "radial",
  bendDepth: 0.65,
  bendCurve: 10,
  refraction: 0.9,
  dispersion: 0.06,
  magnify: 0,
  frostMix: 1,
  frostEdge: 1,
  saturation: 1.45,
  light: 0.35,
  cursorLight: false,
  shadow: 0,
  borderColor: "#ffffff",
  borderAlpha: 0.45,
  borderWidth: 1,
  outlineColor: "#000000",
  outlineAlpha: 0.08,
  outlineWidth: 0.2,
  dark: {
    tintColor: "#202124",
    tint: 0.78,
    borderColor: "#ffffff",
    borderAlpha: 0.26,
    outlineColor: "#000000",
    outlineAlpha: 0.25,
  },
};

export const FREETV_DOCK_OPTICS: GlassOptics = {
  bendMode: "edge",
  refraction: 0.95,
  dispersion: 0.14,
  magnify: 0.08,
  frostMix: 0.92,
  frostEdge: 0.78,
  saturation: 1.4,
  light: 0.85,
  rim: 0.95,
  fresnel: 0.75,
  reflection: 0.85,
  mirror: 0.8,
  shadow: 0.85,
  borderColor: "#ffffff",
  borderAlpha: 0.55,
  borderWidth: 1,
  dark: {
    tintColor: "#1b1c20",
    tint: 0.62,
    borderColor: "#ffffff",
    borderAlpha: 0.26,
    outlineColor: "#000000",
    outlineAlpha: 0.24,
  },
};

export const FREETV_MEDIA_OPTICS: GlassOptics = {
  bendMode: "edge",
  refraction: 0.85,
  dispersion: 0.1,
  magnify: 0.06,
  frostMix: 0.9,
  frostEdge: 0.75,
  saturation: 1.3,
  light: 0.55,
  rim: 0.9,
  fresnel: 0.7,
  reflection: 0.75,
  mirror: 0.2,
  shadow: 0.7,
  tintColor: "#141519",
  borderColor: "#ffffff",
  borderAlpha: 0.28,
  borderWidth: 0.95,
  outlineColor: "#000000",
  outlineAlpha: 0.26,
  outlineWidth: 0.2,
  dark: {
    tintColor: "#141519",
    tint: 0.62,
    borderColor: "#ffffff",
    borderAlpha: 0.28,
    outlineColor: "#000000",
    outlineAlpha: 0.26,
  },
};

export const FREETV_BUTTON_OPTICS: GlassOptics = {
  bendMode: "edge",
  refraction: 0.88,
  dispersion: 0.1,
  magnify: 0.05,
  frostMix: 0.9,
  frostEdge: 0.75,
  saturation: 1.35,
  light: 0.9,
  rim: 0.95,
  fresnel: 0.75,
  reflection: 0.8,
  mirror: 0.6,
  shadow: 0.28,
  borderColor: "#ffffff",
  borderAlpha: 0.5,
  borderWidth: 0.9,
  dark: {
    tintColor: "#28292e",
    tint: 0.34,
    borderColor: "#ffffff",
    borderAlpha: 0.24,
    outlineColor: "#000000",
    outlineAlpha: 0.2,
  },
};

export const FREETV_PRIMARY_BUTTON_OPTICS: GlassOptics = {
  bendMode: "edge",
  refraction: 0.88,
  dispersion: 0.08,
  magnify: 0.04,
  frostMix: 0.9,
  frostEdge: 0.75,
  saturation: 1.2,
  light: 0.32,
  rim: 0.72,
  fresnel: 0.28,
  reflection: 0.26,
  caustic: 0.2,
  mirror: 0,
  shadow: 0.32,
  borderColor: "#ffffff",
  borderAlpha: 0.28,
  borderWidth: 0.85,
  dark: {
    tintColor: "#262a34",
    tint: 0.86,
    borderColor: "#ffffff",
    borderAlpha: 0.28,
    outlineColor: "#000000",
    outlineAlpha: 0.22,
  },
};

export const FREETV_INPUT_OPTICS: GlassOptics = {
  bendMode: "radial",
  bendDepth: 0.5,
  bendCurve: 12,
  refraction: 0.68,
  dispersion: 0,
  magnify: 0,
  frostMix: 1,
  frostEdge: 1,
  saturation: 1.3,
  light: 0.25,
  cursorLight: false,
  shadow: 0.16,
  borderColor: "#000000",
  borderAlpha: 0.05,
  borderWidth: 0.9,
  dark: {
    tintColor: "#242528",
    tint: 0.72,
    borderColor: "#ffffff",
    borderAlpha: 0.2,
    outlineColor: "#000000",
    outlineAlpha: 0.2,
  },
};
