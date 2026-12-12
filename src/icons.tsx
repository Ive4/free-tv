import { useEffect, useRef, type ComponentProps, type CSSProperties } from "react";
import type { IconHandle } from "@animateicons/react";
import {
  ActivityIcon, Add01Icon, ArrowRightDoubleIcon, ArrowUpToLineIcon, BlocksIcon, BrowserIcon, Cancel01Icon,
  CheckIcon, ChevronDownIcon, ChevronLeftIcon, ChevronRightIcon, Clock01Icon,
  CollapseIcon, CopyIcon, CpuIcon, Database01Icon, Delete02Icon, DownloadIcon, EyeIcon, File01Icon,
  Film01Icon, FireIcon, FlashIcon, FullScreenIcon, GridViewIcon, HeartIcon,
  Home01Icon, Image01Icon, InformationCircleIcon, Layers01Icon, LeftToRightListBulletIcon, Link01Icon,
  LockKeyholeIcon, Message01Icon, Mic01Icon, MinimizeScreenIcon, MinusSignIcon,
  Moon01Icon, MoreHorizontalIcon, NotificationIcon, PauseIcon, PhoneIcon, PlayIcon, QrCodeScanIcon,
  Refresh01Icon, RepositoryIcon, SearchIcon, SecurityCheckIcon, Settings01Icon, ShuffleIcon, SlidersHorizontalIcon, SparkleIcon, StarIcon, StopIcon,
  Sun01Icon, Timer01Icon, UserIcon, VolumeHighIcon, VolumeMute02Icon,
} from "@animateicons/react/huge";
import { SkipBackIcon, SkipForwardIcon } from "@animateicons/react/lucide";
import { MOTION_PRESETS, REDUCED_MOTION_QUERY } from "./motion";
import { useStore } from "./store";
import "./icons.css";

type IconProps = Pick<ComponentProps<typeof Home01Icon>, "size" | "className" | "style"> & {
  strokeWidth?: number;
};

function createIcon(Glyph: typeof Home01Icon, filled = false) {
  return function Icon({ size = 24, className = "", style, strokeWidth = 2 }: IconProps) {
    const element = useRef<HTMLSpanElement>(null);
    const handle = useRef<IconHandle>(null);
    // The standalone cache window also renders icons, without an AppProvider.
    const motionLevel = useStore()?.motionLevel ?? "medium";

    useEffect(() => {
      if (motionLevel === "off") return;
      const control = element.current!.closest<HTMLElement>('button, a, summary, [role="button"], [data-icon-trigger]')
        ?? element.current!;
      const icon = handle.current!;
      const hover = matchMedia("(hover: hover) and (pointer: fine)");
      const reducedMotion = matchMedia(REDUCED_MOTION_QUERY);
      const start = (event: PointerEvent) => {
        if (event.pointerType !== "mouse" || !hover.matches || reducedMotion.matches
          || control.matches(':disabled, [aria-disabled="true"]')) return;
        icon.startAnimation();
      };
      const stop = () => icon.stopAnimation();
      control.addEventListener("pointerenter", start);
      control.addEventListener("pointerleave", stop);
      hover.addListener(stop);
      reducedMotion.addListener(stop);
      return () => {
        control.removeEventListener("pointerenter", start);
        control.removeEventListener("pointerleave", stop);
        hover.removeListener(stop);
        reducedMotion.removeListener(stop);
        stop();
      };
    }, [motionLevel]);

    const iconStyle: CSSProperties & { "--hg-icon-stroke": number } = {
      "--hg-icon-stroke": strokeWidth,
      ...style,
    };
    return <span ref={element} className={`hg-icon${filled ? " hg-icon-filled" : ""} ${className}`}
      style={iconStyle} aria-hidden="true" data-icon={Glyph.displayName}>
      <Glyph ref={handle} size={size} isAnimated={false}
        duration={MOTION_PRESETS[motionLevel].button / 500}/>
    </span>;
  };
}

export const IHome = createIcon(Home01Icon);
export const ISearch = createIcon(SearchIcon);
export const IGrid = createIcon(GridViewIcon);
export const IUser = createIcon(UserIcon);
export const IHeart = createIcon(HeartIcon);
export const IHeartF = createIcon(HeartIcon, true);
export const IStar = createIcon(StarIcon);
export const IStarF = createIcon(StarIcon, true);
export const ICommentF = createIcon(Message01Icon);
export const IExpand = createIcon(FullScreenIcon);
export const ICompress = createIcon(CollapseIcon);
export const IBack = createIcon(ChevronLeftIcon);
export const IChevR = createIcon(ChevronRightIcon);
export const IPlayF = createIcon(PlayIcon, true);
export const IPauseF = createIcon(PauseIcon, true);
export const IPlus = createIcon(Add01Icon);
export const ICheck = createIcon(CheckIcon);
export const IClose = createIcon(Cancel01Icon);
export const IFireF = createIcon(FireIcon, true);
export const IMore = createIcon(MoreHorizontalIcon);
export const ILockF = createIcon(LockKeyholeIcon);
export const IBoltF = createIcon(FlashIcon, true);
export const IVol = createIcon(VolumeHighIcon);
export const IVolMute = createIcon(VolumeMute02Icon);
export const ISettings = createIcon(Settings01Icon);
export const ITrash = createIcon(Delete02Icon);
export const IDownload = createIcon(DownloadIcon);
export const ILink = createIcon(Link01Icon);
export const IHist = createIcon(Clock01Icon);
export const IMic = createIcon(Mic01Icon);
export const IRefresh = createIcon(Refresh01Icon);
export const ISparkF = createIcon(SparkleIcon, true);
export const IMinus = createIcon(MinusSignIcon);
export const ISquare = createIcon(StopIcon);
export const IPip = createIcon(MinimizeScreenIcon);
export const IChevronDown = createIcon(ChevronDownIcon);
export const IRestore = createIcon(CopyIcon);
export const ITheater = createIcon(Film01Icon);
export const ITelevision = createIcon(BrowserIcon);
export const IQrScan = createIcon(QrCodeScanIcon);
export const INext = createIcon(ArrowRightDoubleIcon);
export const ISkipBack = createIcon(SkipBackIcon, true);
export const ISkipForward = createIcon(SkipForwardIcon, true);
export const ISun = createIcon(Sun01Icon);
export const IMoon = createIcon(Moon01Icon);
export const ICpu = createIcon(CpuIcon);
export const IPhone = createIcon(PhoneIcon);
export const IList = createIcon(LeftToRightListBulletIcon);
export const IFileText = createIcon(File01Icon);
export const IInfo = createIcon(InformationCircleIcon);
export const IPin = createIcon(ArrowUpToLineIcon);
export const IPlugin = createIcon(BlocksIcon);
export const ISource = createIcon(RepositoryIcon);
export const ICache = createIcon(Database01Icon);
export const ILayers = createIcon(Layers01Icon);
export const ITimer = createIcon(Timer01Icon);
export const IEye = createIcon(EyeIcon);
export const IShield = createIcon(SecurityCheckIcon);
export const IShuffle = createIcon(ShuffleIcon);
export const IImage = createIcon(Image01Icon);
export const IActivity = createIcon(ActivityIcon);
export const IBell = createIcon(NotificationIcon);
export const IBellF = createIcon(NotificationIcon, true);
export const IFilter = createIcon(SlidersHorizontalIcon);
