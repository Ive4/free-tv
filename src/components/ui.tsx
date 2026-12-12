import React, { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { clsx } from "clsx";
import { LoadingSpinner } from "./LoadingStatus";
import { GlassButton, type GlassButtonProps, type GlassButtonSize } from "./liquid-glass/glass-button";
import { GlassCard } from "./liquid-glass/glass-card";
import { GlassDialog, GlassDialogContent } from "./liquid-glass/glass-dialog";
import { GlassLayer, useGlassDisabled } from "./liquid-glass/glass-layer";
import { GlassLens } from "./liquid-glass/glass-lens";
import { drawTrack, scaleOptics } from "./liquid-glass/controls/glass/draw";
import { PRESS, pressedLens, saturate, sliderOptics, stepSpring, type Spring } from "./liquid-glass/controls/glass/physics";
import { useGlassCanvas } from "./liquid-glass/controls/glass/useGlassCanvas";
import {
  FREETV_BUTTON_OPTICS,
  FREETV_DIALOG_OPTICS,
  FREETV_PANEL_OPTICS,
  FREETV_PRIMARY_BUTTON_OPTICS,
  hasWebGL2Glass,
  useGlassPreferences,
} from "./liquidGlassSupport";
import "./ui.css";

type ButtonProps = React.ComponentPropsWithRef<"button"> & {
  variant?: "primary" | "secondary";
  size?: GlassButtonSize;
  loading?: boolean;
};

export function Button({ type = "button", variant = "secondary", size = "md", loading = false, disabled, className, children, ...props }: ButtonProps) {
  const { glassEnabled, motionOff, theme } = useGlassPreferences();
  const isPrimary = variant === "primary";
  const tint = isPrimary
    ? (theme === "dark" ? 0.34 : 0.76)
    : (theme === "dark" ? 0.16 : 0.56);

  return (
    <GlassButton
      {...(props as unknown as Omit<GlassButtonProps, "children" | "className">)}
      type={type}
      size={size}
      disabled={disabled || loading}
      aria-busy={loading || props["aria-busy"] || undefined}
      icon={loading ? <LoadingSpinner /> : undefined}
      iconPosition="start"
      material={isPrimary ? "tinted" : "clear"}
      blur={isPrimary ? 8 : 6}
      tint={tint}
      swell={!motionOff}
      pull={isPrimary && !motionOff}
      optics={isPrimary ? FREETV_PRIMARY_BUTTON_OPTICS : FREETV_BUTTON_OPTICS}
      data-variant={variant}
      className={clsx("hg-button", !glassEnabled && "hg-glass-off", className)}
    >
      {children}
    </GlassButton>
  );
}

type IconButtonProps = Omit<ButtonProps, "variant" | "aria-label"> & { "aria-label": string };

export function IconButton({ className, loading = false, disabled, children, ...props }: IconButtonProps) {
  return (
    <Button
      {...props}
      disabled={disabled || loading}
      aria-busy={loading || props["aria-busy"] || undefined}
      className={clsx("hg-icon-button", className)}
    >
      {loading ? <LoadingSpinner size={18} /> : children}
    </Button>
  );
}

export function Panel({ as: Element = "div", className, children, ...props }: React.HTMLAttributes<HTMLElement> & {
  as?: "div" | "section";
}) {
  const { theme } = useGlassPreferences();
  return (
    <GlassCard
      as={Element}
      blur={6}
      tint={theme === "dark" ? 0.78 : 0.88}
      optics={FREETV_PANEL_OPTICS}
      className={clsx("hg-panel", className)}
      {...props}
    >
      {children}
    </GlassCard>
  );
}

type SegmentedControlOption<Value extends string> = {
  value: Value;
  label: React.ReactNode;
  onSelect?: () => void;
};

type SegmentedControlProps<Value extends string> = {
  as?: "div" | "nav";
  className?: string;
  label: string;
  options: readonly SegmentedControlOption<Value>[];
  value: NoInfer<Value>;
  onChange: (value: NoInfer<Value>) => void;
  disabled?: boolean;
};

export function SegmentedControl<Value extends string>({
  as: Element = "div", className, label, options, value, onChange, disabled = false,
}: SegmentedControlProps<Value>) {
  const { glassEnabled } = useGlassPreferences();
  const lensActive = glassEnabled && !disabled;

  return (
    <Element
      className={clsx("hg-segmented", className)}
      data-glass-host={lensActive ? "" : undefined}
      role={Element === "div" ? "group" : undefined}
      aria-label={label}
    >
      {lensActive && <GlassLens value={value} itemSelector="button.hg-segment" />}
      {options.map(option => {
        const selected = !option.onSelect && value === option.value;
        return (
          <button
            key={option.value}
            type="button"
            disabled={disabled}
            data-glass-lens-item=""
            className="hg-segment"
            aria-pressed={option.onSelect ? undefined : selected}
            onClick={() => option.onSelect ? option.onSelect() : onChange(option.value)}
          >
            {selected && <span data-glass-highlight="" aria-hidden="true" className="hg-segment-highlight" />}
            <span className="hg-segment-label">{option.label}</span>
          </button>
        );
      })}
    </Element>
  );
}

/* ——— 头像 ——— */
export function Avatar({ hue = 250, icon, name, size = 40, ring = false, className = "" }: {
  hue?: number; icon?: React.ReactNode; name?: string; size?: number; ring?: boolean; className?: string;
}) {
  const inner = (
    <div className="w-full h-full rounded-full flex items-center justify-center overflow-hidden font-semibold"
      style={{ background: `hsl(${hue} 22% 30%)`, color: `hsl(${hue} 70% 88%)` }}>
      {icon ?? <span style={{ fontSize: size * 0.42 }} className="leading-none">{(name || "H").replace(/^@/, "")[0].toUpperCase()}</span>}
    </div>
  );
  return (
    <div className={`shrink-0 ${className}`} style={{ width: size, height: size }}>
      {ring ? <div className="w-full h-full rounded-full p-[2px] bg-primary"><div className="w-full h-full rounded-full bg-bg p-[2px]">{inner}</div></div> : inner}
    </div>
  );
}

/* ——— 底部弹层 ——— */
export function Sheet({ open, onClose, children, z = "z-40", theme: forcedTheme }: {
  open: boolean;
  onClose: () => void;
  children: React.ReactNode;
  z?: string;
  theme?: "dark" | "light";
}) {
  const { theme: appTheme } = useGlassPreferences();
  const effectiveTheme = forcedTheme ?? appTheme;
  const [render, setRender] = useState(open);
  useEffect(() => {
    if (open) setRender(true);
    else { const t = window.setTimeout(() => setRender(false), 230); return () => window.clearTimeout(t); }
  }, [open]);
  if (!render) return null;
  return (
    <div data-theme={forcedTheme} className={`absolute inset-0 ${z}`}>
      <div className={`absolute inset-0 ${open ? "a-fade" : "opacity-0 transition-opacity duration-200"}`}
        style={{ background: "rgba(0,0,0,.55)" }} onClick={onClose} />
      <GlassCard
        data-theme={effectiveTheme}
        blur={12}
        tint={effectiveTheme === "dark" ? 0.78 : 0.9}
        optics={FREETV_DIALOG_OPTICS}
        className={clsx(
          "hg-glass-sheet absolute bottom-0 inset-x-0 bg-s2 elev-3 overflow-hidden",
          forcedTheme === "dark" && "hg-player-sheet",
          open ? "a-sheet" : "a-sheet-out",
        )}
        style={{
          paddingBottom: "var(--sab, 0px)",
          borderTopLeftRadius: "24px",
          borderTopRightRadius: "24px",
          borderBottomLeftRadius: 0,
          borderBottomRightRadius: 0,
        }}
      >
        <div className="pt-3 pb-1 flex justify-center relative z-[1]"><div className="w-9 h-1 rounded-full bg-dim/70" /></div>
        <div className="relative z-[1]">{children}</div>
      </GlassCard>
    </div>
  );
}

/* ——— 居中弹窗（基于官网 GlassDialog） ——— */
type ModalProps = {
  open: boolean;
  onClose: () => void;
  children: React.ReactNode;
  width?: number;
  alert?: boolean;
  className?: string;
  "aria-label"?: string;
  "aria-labelledby"?: string;
  "aria-describedby"?: string;
};

export function Modal({
  open,
  onClose,
  children,
  width = 340,
  alert = false,
  className,
  ...aria
}: ModalProps) {
  const { theme } = useGlassPreferences();
  const content = (
    <GlassDialogContent
      inline
      dim={0.58}
      blur={12}
      tint={theme === "dark" ? 0.74 : 0.88}
      optics={FREETV_DIALOG_OPTICS}
      className={clsx("hg-glass-modal rounded-[24px] p-0! bg-s3 elev-3", className)}
      style={{ width, maxWidth: "calc(100% - 2rem)" }}
      {...aria}
    >
      {children}
    </GlassDialogContent>
  );

  if (alert) {
    return (
      <GlassDialog alert open={open} onOpenChange={(next) => { if (!next) onClose(); }}>
        {content}
      </GlassDialog>
    );
  }
  return (
    <GlassDialog open={open} modal="trap-focus" onOpenChange={(next) => { if (!next) onClose(); }}>
      {content}
    </GlassDialog>
  );
}

/* ——— 液态玻璃原生选择器（保持 native select 兼容 Playwright selectOption） ——— */
type GlassNativeSelectProps = React.ComponentPropsWithRef<"select"> & {
  wrapperClassName?: string;
  forcedTheme?: "dark" | "light";
};

export function GlassNativeSelect({
  className,
  wrapperClassName,
  forcedTheme,
  children,
  disabled,
  ...props
}: GlassNativeSelectProps) {
  const { glassEnabled, motionOff, theme } = useGlassPreferences();
  const effectiveTheme = forcedTheme ?? theme;
  return (
    <span
      data-theme={forcedTheme}
      data-glass-host={glassEnabled ? "" : undefined}
      className={clsx(
        "hg-glass-native-select relative inline-flex items-center rounded-full align-middle",
        disabled && "opacity-45 cursor-not-allowed",
        wrapperClassName,
      )}
    >
      {glassEnabled && (
        <GlassLayer
          material="clear"
          blur={6}
          tint={effectiveTheme === "dark" ? 0.16 : 0.56}
          swell={!motionOff}
          pull={false}
          optics={FREETV_BUTTON_OPTICS}
        />
      )}
      <select
        {...props}
        disabled={disabled}
        className={clsx("hg-glass-native-select-control", className)}
      >
        {children}
      </select>
      <svg
        aria-hidden="true"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        className="hg-glass-native-select-chevron pointer-events-none"
      >
        <path d="m6 9 6 6 6-6" />
      </svg>
    </span>
  );
}

/* ——— 开关（Liquid Glass 物理弹簧 + WebGL2 透镜） ——— */
const SWITCH_TRACK = { w: 137, h: 60 };
const SWITCH_KNOB = { w: 81, h: 51 };
const SWITCH_PAD = (SWITCH_TRACK.h - SWITCH_KNOB.h) / 2;
const SWITCH_MARGIN = { x: 60, top: 50, bottom: 130 };
const SWITCH_HEIGHT = 26;
const SWITCH_UNIT = SWITCH_HEIGHT / SWITCH_TRACK.h;
const SWITCH_W = SWITCH_TRACK.w * SWITCH_UNIT;
const SWITCH_H = SWITCH_HEIGHT;
const SWITCH_TRAVEL = SWITCH_TRACK.w - SWITCH_KNOB.w - SWITCH_PAD * 2;
const SWITCH_FLICK = { speed: 0.11, window: 80 };

function ToggleGlassCanvas({ on, accent, sim }: {
  on: boolean;
  accent: string;
  sim: React.MutableRefObject<{
    pos: Spring;
    press: Spring;
    pressed: boolean;
    dragPos: number | null;
  }>;
}) {
  const { canvasRef, invalidate } = useGlassCanvas({
    width: (SWITCH_TRACK.w + SWITCH_MARGIN.x * 2) * SWITCH_UNIT,
    height: (SWITCH_TRACK.h + SWITCH_MARGIN.top + SWITCH_MARGIN.bottom) * SWITCH_UNIT,
    unit: SWITCH_UNIT,
    cursorLight: true,
    step(dt, reduced) {
      const s = sim.current;
      const target = s.dragPos ?? (on ? 1 : 0);
      if (reduced) {
        s.pos = { x: target, v: 0 };
        s.press = { x: s.pressed ? 1 : 0, v: 0 };
        return false;
      }
      const travelling = s.dragPos === null && Math.abs(s.pos.x - target) > 0.08;
      const a = s.dragPos !== null ? stepSpring(s.pos, target, 40, 1, dt) : stepSpring(s.pos, target, 15, 0.7, dt);
      const b = stepSpring(s.press, s.pressed || travelling ? 1 : 0, PRESS.omega, PRESS.zeta, dt);
      return a || b;
    },
    draw(bg, _fg, tokens) {
      const s = sim.current;
      drawTrack(bg, {
        x: SWITCH_MARGIN.x * SWITCH_UNIT,
        y: (SWITCH_MARGIN.top + SWITCH_TRACK.h / 2) * SWITCH_UNIT,
        length: SWITCH_W,
        height: SWITCH_H,
        fillEnd: (SWITCH_MARGIN.x + SWITCH_TRACK.w) * SWITCH_UNIT,
        track: tokens.track,
        accent,
        fillOpacity: saturate(s.pos.x),
      });
      const k = (SWITCH_KNOB.h * 1.55) / 120;
      const o = { ...scaleOptics(sliderOptics, k), refraction: 26, cornerRadius: 999 };
      const lens = pressedLens(s.press.x, SWITCH_KNOB, { w: SWITCH_KNOB.w * 1.55, h: SWITCH_KNOB.h * 1.55 }, 1, o);
      return {
        ...lens,
        x: SWITCH_MARGIN.x + SWITCH_PAD + SWITCH_KNOB.w / 2 + s.pos.x * SWITCH_TRAVEL,
        y: SWITCH_MARGIN.top + SWITCH_TRACK.h / 2,
        stretchX: 1,
        stretchY: 1,
        shiftX: 0,
        frostCenter: "#ffffff",
        frostEdge: "#e9ebef",
      };
    },
  });

  useEffect(() => {
    invalidate();
  }, [on, accent, invalidate]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      className="pointer-events-none absolute max-w-none"
      style={{
        left: -SWITCH_MARGIN.x * SWITCH_UNIT,
        top: -SWITCH_MARGIN.top * SWITCH_UNIT,
        width: (SWITCH_TRACK.w + SWITCH_MARGIN.x * 2) * SWITCH_UNIT,
        height: (SWITCH_TRACK.h + SWITCH_MARGIN.top + SWITCH_MARGIN.bottom) * SWITCH_UNIT,
      }}
    />
  );
}

export function Toggle({ on, onChange, label, disabled = false }: { on: boolean; onChange: (b: boolean) => void; label?: string; disabled?: boolean }) {
  const { glassEnabled, theme } = useGlassPreferences();
  const glassDisabled = useGlassDisabled();
  const showGlass = glassEnabled && !glassDisabled && hasWebGL2Glass();
  const accent = theme === "dark" ? "#30d158" : "#34c759";

  const sim = useRef({
    pos: { x: on ? 1 : 0, v: 0 } as Spring,
    press: { x: 0, v: 0 } as Spring,
    pressed: false,
    dragPos: null as number | null,
  });
  const drag = useRef<{ id: number; startX: number; startPos: number; moved: boolean; trail: { x: number; t: number }[] } | null>(null);
  const suppressClick = useRef(false);

  const localX = (e: ReactPointerEvent<HTMLButtonElement>) => e.clientX - e.currentTarget.getBoundingClientRect().left;

  const onPointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (!showGlass || disabled || e.button !== 0 || drag.current) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    sim.current.pressed = true;
    drag.current = { id: e.pointerId, startX: localX(e), startPos: on ? 1 : 0, moved: false, trail: [{ x: localX(e), t: e.timeStamp }] };
  };

  const onPointerMove = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const d = drag.current;
    if (!d || e.pointerId !== d.id) return;
    d.trail.push({ x: localX(e), t: e.timeStamp });
    while (d.trail.length > 2 && e.timeStamp - d.trail[0].t > SWITCH_FLICK.window) d.trail.shift();
    const dx = localX(e) - d.startX;
    if (!d.moved && Math.abs(dx) < 3) return;
    d.moved = true;
    sim.current.dragPos = saturate(d.startPos + dx / (SWITCH_TRAVEL * SWITCH_UNIT));
  };

  const onPointerUp = (e: ReactPointerEvent<HTMLButtonElement>) => {
    const d = drag.current;
    if (d && e.pointerId !== d.id) return;
    drag.current = null;
    const s = sim.current;
    s.pressed = false;
    if (!d) return;
    if (e.type === "pointercancel") {
      s.dragPos = null;
      return;
    }
    if (d.moved) {
      const first = d.trail[0];
      const span = e.timeStamp - first.t;
      const speed = span > 0 && span <= SWITCH_FLICK.window * 2 ? (localX(e) - first.x) / span : 0;
      const next = Math.abs(speed) >= SWITCH_FLICK.speed ? speed > 0 : (s.dragPos ?? 0) > 0.5;
      s.dragPos = null;
      suppressClick.current = true;
      window.setTimeout(() => { suppressClick.current = false; }, 50);
      if (next !== on) onChange(next);
    } else {
      s.dragPos = null;
    }
  };

  return (
    <button
      type="button"
      disabled={disabled}
      onClick={() => {
        if (suppressClick.current) {
          suppressClick.current = false;
          return;
        }
        onChange(!on);
      }}
      onPointerDown={showGlass ? onPointerDown : undefined}
      onPointerMove={showGlass ? onPointerMove : undefined}
      onPointerUp={showGlass ? onPointerUp : undefined}
      onPointerCancel={showGlass ? onPointerUp : undefined}
      aria-pressed={on}
      aria-label={label}
      data-theme={theme}
      className={clsx(
        "hg-toggle relative shrink-0 rounded-full transition-colors duration-200 disabled:opacity-50 disabled:cursor-wait",
        showGlass ? "hg-glass-switch touch-none" : "",
      )}
      style={showGlass ? { width: SWITCH_W, height: SWITCH_H } : undefined}
    >
      {showGlass ? (
        <ToggleGlassCanvas on={on} accent={accent} sim={sim} />
      ) : (
        <span className={clsx("hg-toggle-thumb absolute top-[3px] w-5 h-5 rounded-full elev-1 transition-all duration-200", on ? "left-[23px] bg-on" : "left-[3px] bg-mut")} />
      )}
    </button>
  );
}
