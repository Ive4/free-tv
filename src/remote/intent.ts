import { classifyPlayback } from "./intentModel.ts";
import { isPlaybackRate, type PlaybackRate } from "../playbackRates.ts";

export type SmartAction =
  | { kind: "search"; query: string }
  | { kind: "resumeHistory"; title?: string }
  | { kind: "pause" | "resume" | "episodes" | "sources" | "restart" | "skipIntro" | "favorite" | "track" }
  | { kind: "seek" | "seekTo"; seconds: number }
  | { kind: "episode"; direction: "previous" | "next" }
  | { kind: "jumpEpisode"; episode: number; season?: number }
  | { kind: "setRate"; rate: PlaybackRate }
  | { kind: "setMuted"; muted: boolean }
  | { kind: "setSubtitle"; mode: "off" | "on" | "zh" }
  | { kind: "setAutoNext"; enabled: boolean }
  | { kind: "playbackStatus"; query: "episode" | "remaining" };

const digits = "零一二三四五六七八九";
const units = new Map([["十", 10], ["百", 100], ["千", 1000]]);

function spokenNumber(value: string): number {
  const normalized = value.normalize("NFKC").replace(/〇/g, "零");
  if (/^[0-9]+$/.test(normalized)) return Number(normalized);
  let total = 0;
  let digit = 0;
  let previousUnit = Infinity;
  for (const char of normalized.replace(/两/g, "二")) {
    const unit = units.get(char);
    if (unit) {
      if (unit >= previousUnit) return NaN;
      total += (digit || 1) * unit;
      digit = 0;
      previousUnit = unit;
    } else {
      const next = digits.indexOf(char);
      if (next < 0 || digit > 0) return NaN;
      digit = next;
    }
  }
  return total + digit;
}

function decimal(value: string): number {
  const [whole, fraction] = value.normalize("NFKC").replace("点", ".").split(".");
  const integer = spokenNumber(whole);
  if (!fraction) return integer;
  const digits = Array.from(fraction, digit => spokenNumber(digit));
  return digits.every(digit => Number.isInteger(digit) && digit >= 0 && digit <= 9)
    ? Number(`${integer}.${digits.join("")}`) : NaN;
}

const politePrefix = /^(?:(?:请问|请|能不能|能|可以|麻烦|帮我|给我|我想|在电视上|先)\s*)+/u;
const endPunctuation = /[.。？！?!]+$/u;
const searchPrefix = /^(?:看一下|看一看|看|搜索一下|搜索|搜一搜|搜一下|搜|找一找|找一下|查一下|找|查)\s*/u;
const chineseNumber = "[零〇一二两三四五六七八九十百千\\d０-９]+";
const decimalNumber = `${chineseNumber}(?:[.点．]${chineseNumber})?`;
const timePart = new RegExp(`\\s*(${chineseNumber}|半)\\s*(小时|分钟?|秒钟?)`, "yu");
const episodePhrase = new RegExp(`^(?:切到|播放|跳到|看|播|选)?\\s*(?:第\\s*(${chineseNumber})\\s*季\\s*)?第\\s*(${decimalNumber})\\s*集$`, "u");
const ratePhrase = new RegExp(`^(?:(?:把)?(?:播放速度|倍速)\\s*)?(?:切到|调到|设为|切换到|用)?\\s*(${decimalNumber})\\s*倍(?:速)?(?:播放)?$`, "u");
const englishActions = new Map<string, SmartAction>([
  ["pause", { kind: "pause" }],
  ["pause playback", { kind: "pause" }],
  ["resume", { kind: "resume" }],
  ["resume playback", { kind: "resume" }],
  ["continue playing", { kind: "resume" }],
  ["show episodes", { kind: "episodes" }],
  ["show the episode list", { kind: "episodes" }],
  ["switch sources", { kind: "sources" }],
  ["change source", { kind: "sources" }],
  ["restart this episode", { kind: "restart" }],
  ["back to the beginning", { kind: "seekTo", seconds: 0 }],
  ["normal speed", { kind: "setRate", rate: 1 }],
  ["mute", { kind: "setMuted", muted: true }],
  ["unmute", { kind: "setMuted", muted: false }],
  ["turn subtitles on", { kind: "setSubtitle", mode: "on" }],
  ["turn subtitles off", { kind: "setSubtitle", mode: "off" }],
  ["show chinese subtitles", { kind: "setSubtitle", mode: "zh" }],
  ["resume what i was watching", { kind: "resumeHistory" }],
  ["skip intro", { kind: "skipIntro" }],
  ["stop after this episode", { kind: "setAutoNext", enabled: false }],
  ["resume autoplay", { kind: "setAutoNext", enabled: true }],
  ["how much time is left", { kind: "playbackStatus", query: "remaining" }],
  ["what episode is this", { kind: "playbackStatus", query: "episode" }],
  ["favorite this show", { kind: "favorite" }],
  ["follow this show", { kind: "track" }],
]);
const englishUnits = "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen".split(" ");
const englishTens = "twenty thirty forty fifty sixty seventy eighty ninety".split(" ");
const compoundSearch = /(?:然后|接着再|同时).*(?:暂停|播放|下一集|上一集|切换)|\b(?:and\s+then|then)\s+(?:pause|resume|skip|rewind|play|switch|search)\b/iu;

function cleanTitle(value: string): string {
  return value.match(/^[《「“"](.+)[》」”"]$/u)?.[1] ?? value;
}

function duration(value: string, english = false): number {
  const phrase = value.trim().normalize("NFKC");
  if (/^\d+:(?:[0-5]?\d:)?[0-5]?\d$/u.test(phrase)) {
    return phrase.split(":").reduce((total, part) => total * 60 + Number(part), 0);
  }
  const units = english ? /\s*(?:and\s+)?(\d+|[a-z]+(?:[- ][a-z]+)?)\s+(hours?|minutes?|seconds?)/gy : timePart;
  units.lastIndex = 0;
  let position = 0;
  let total = 0;
  let previous = Infinity;
  while (position < phrase.length) {
    const part = units.exec(phrase);
    if (!part) return NaN;
    const scale = /^(?:小|h)/u.test(part[2]) ? 3600 : /^(?:分|m)/u.test(part[2]) ? 60 : 1;
    if (scale >= previous) return NaN;
    const count = part[1] === "半" ? 0.5 : english ? englishNumber(part[1]) : spokenNumber(part[1]);
    total += count * scale;
    position = units.lastIndex;
    previous = scale;
    if (!english && phrase.slice(position) === "半") return total + scale / 2;
  }
  return position > 0 ? total : NaN;
}

function positionAction(seconds: number, absolute: boolean, backward = false): SmartAction | null {
  if (!Number.isSafeInteger(seconds) || seconds < (absolute ? 0 : 1) || seconds > (absolute ? 0xffffffff : 3600)) return null;
  return { kind: absolute ? "seekTo" : "seek", seconds: backward ? -seconds : seconds };
}

function episodeNumber(episode: number, season?: number): SmartAction | null {
  if (!Number.isFinite(episode) || episode < 0 || (season !== undefined && (!Number.isInteger(season) || season < 0 || season > 0xffffffff))) return null;
  return season === undefined ? { kind: "jumpEpisode", episode } : { kind: "jumpEpisode", season, episode };
}

function englishNumber(value: string): number {
  if (/^\d+$/.test(value)) return Number(value);
  const unit = englishUnits.indexOf(value);
  if (unit >= 0) return unit;
  const [tens, ones] = value.split(/[- ]+/u);
  const count = englishTens.indexOf(tens);
  const remainder = ones === undefined ? 0 : englishUnits.indexOf(ones);
  return count >= 0 && remainder >= 0 && remainder < 10 ? (count + 2) * 10 + remainder : NaN;
}

function englishAction(command: string): SmartAction | null {
  const action = command.toLowerCase().replace(/\s+/gu, " ");
  const direct = englishActions.get(action);
  if (direct) return direct;
  const episode = action.match(/^(?:(?:play|go to|skip to) (?:the )?)?(next|previous) episode$/u);
  if (episode) return { kind: "episode", direction: episode[1] === "next" ? "next" : "previous" };
  const numbered = action.match(/^(?:(?:play|watch|go to) )?episode (\d+(?:\.\d+)?|[a-z]+(?:[- ][a-z]+)??)(?: (?:of )?season (\d+|[a-z]+(?:[- ][a-z]+)?))?$/u);
  if (numbered) return episodeNumber(/^\d/u.test(numbered[1]) ? Number(numbered[1]) : englishNumber(numbered[1]), numbered[2] === undefined ? undefined : englishNumber(numbered[2]));
  const rate = action.match(/^(?:(?:set |change )?(?:playback )?speed to |play at )?(\d+(?:\.\d+)?)\s*(?:x|times)$/u);
  if (rate) {
    const value = Number(rate[1]);
    return isPlaybackRate(value) ? { kind: "setRate", rate: value } : null;
  }
  const absolute = action.match(/^(?:jump to|seek to|go to) (.+)$/u);
  if (absolute) return positionAction(duration(absolute[1], true), true);
  const seek = action.match(/^(fast forward|skip forward|rewind|go back|skip back) (.+)$/u);
  return seek ? positionAction(duration(seek[2], true), false, /back|rewind/u.test(seek[1])) : null;
}

export function parseRemoteIntent(input: string): SmartAction | null {
  const phrase = input.trim().replace(endPunctuation, "").trim();
  if (!phrase || phrase.length > 1024) return null;
  const command = phrase.replace(/^刚才没听清[，,]\s*/u, "").replace(politePrefix, "")
    .replace(/^(?:(?:please|could you|can you)[,，]?\s+)+/iu, "");
  if (/^(?:别|不要|不想|不用|不必|先别)/u.test(command)) return null;
  const action = command.replace(/(?:一下|一会儿|吧|好吗)$/u, "").trim();
  const inEnglish = englishAction(action);
  if (inEnglish) return inEnglish;
  const episode = action.match(/^(?:切到|播放|跳到|看|播)?([上下])一?集$/u);
  if (episode) return { kind: "episode", direction: episode[1] === "上" ? "previous" : "next" };
  const numbered = action.match(episodePhrase);
  if (numbered) return episodeNumber(decimal(numbered[2]), numbered[1] === undefined ? undefined : spokenNumber(numbered[1]));
  const prefix = command.match(searchPrefix) ?? command.match(/^(?:search(?:\s+for)?|find)\s+/iu);
  if (prefix) {
    const query = command.slice(prefix[0].length).replace(/^[,，]\s*|\s+[吗吧]$/gu, "").trim();
    if (!query || compoundSearch.test(query)) return null;
    return { kind: "search", query: cleanTitle(query) };
  }

  if (/^(?:暂停(?:播放)?|停一停|停|先停)$/u.test(action)) return { kind: "pause" };
  if (/^(?:继续(?:播放|播)?|(?:继续|接着)(?:看|播)(?:这(?:一)?集)?|恢复播放)$/u.test(action)) return { kind: "resume" };
  const history = action.match(/^(?:接着看|继续看|续播)\s*(.+)$/u) ?? action.match(/^(?:resume|continue watching)\s+(.+)$/iu);
  if (history) {
    const title = cleanTitle(history[1].trim());
    if (compoundSearch.test(title)) return null;
    return /^(?:上次(?:看(?:的)?)?(?:那部|的那部)?|上一部)$/u.test(title) ? { kind: "resumeHistory" } : { kind: "resumeHistory", title };
  }
  if (/^(?:(?:打开|显示|查看)(?:一下)?|我想)?选集(?:面板|列表)?$/u.test(action)) return { kind: "episodes" };
  if (/^(?:换源|换个片源|换一个片源|切换片源|打开换源(?:面板)?)$/u.test(action)) return { kind: "sources" };
  if (/^(?:这(?:一)?集从头(?:播|播放|看)|从头(?:播|播放|看)(?:这集)?|重播这集|这集重播)$/u.test(action)) return { kind: "restart" };
  if (/^(?:回到|跳到)(?:视频)?开头$/u.test(action)) return { kind: "seekTo", seconds: 0 };
  if (/^(?:恢复|切回|回到)(?:正常(?:播放)?速度|原速|正常播放)$/u.test(action)) return { kind: "setRate", rate: 1 };
  const rate = action.match(ratePhrase);
  if (rate) {
    const value = decimal(rate[1]);
    return isPlaybackRate(value) ? { kind: "setRate", rate: value } : null;
  }
  if (/^(?:静音|关(?:掉|闭)?声音)$/u.test(action)) return { kind: "setMuted", muted: true };
  if (/^(?:取消静音|恢复声音|打开声音)$/u.test(action)) return { kind: "setMuted", muted: false };
  const subtitles = action.match(/^(打开|开启|显示|关|关掉|关闭)(中文)?字幕$/u);
  if (subtitles) return { kind: "setSubtitle", mode: subtitles[1].startsWith("关") ? "off" : subtitles[2] ? "zh" : "on" };
  if (/^(?:切到|切换到|换成)中文字幕$/u.test(action)) return { kind: "setSubtitle", mode: "zh" };
  if (/^(?:跳过|略过)片头$/u.test(action)) return { kind: "skipIntro" };
  if (/^(?:这(?:一)?集(?:播完|看完)就停|播完这(?:一)?集(?:就)?停|关闭连播)$/u.test(action)) return { kind: "setAutoNext", enabled: false };
  if (/^(?:继续|恢复|打开|开启)(?:自动)?连播$/u.test(action)) return { kind: "setAutoNext", enabled: true };
  if (/^(?:(?:这(?:一)?集|这个视频)?还剩(?:多久|多长时间)|这(?:一)?集还要播多久)$/u.test(action)) return { kind: "playbackStatus", query: "remaining" };
  if (/^(?:(?:我)?(?:看到|播到)第几集(?:了)?|当前(?:是)?第几集|这(?:一)?集是第几集)$/u.test(action)) return { kind: "playbackStatus", query: "episode" };
  if (/^(?:收藏这部(?:剧|作品|影片)?|把这部(?:剧|作品|影片)?加到收藏)$/u.test(action)) return { kind: "favorite" };
  if (/^(?:追更这部(?:剧|作品)?|开始追更这部(?:剧|作品)?)$/u.test(action)) return { kind: "track" };
  const absolute = action.match(/^(?:跳到|定位到|从)\s*(.+?)(?:开始播放|开始播)?$/u);
  if (absolute) return positionAction(duration(absolute[1]), true);
  const seek = action.match(/^(往前快进|向前快进|往前跳|快进|往回退|往回|向后退|退回|快退|后退|倒回|回退)\s*(.+)$/u);
  if (!seek) {
    if (/[不要别]/u.test(action.replace(/我要|我想要|需要/g, "")) ||
        /然后|接着再|同时|还是|的时候|如果|选哪个|怎么|如何|正在|按钮|在哪|之前|有几个/u.test(action)) return null;
    const kind = classifyPlayback(action.replace(/^(?:(?:让|把)?电视(?:先)?|把)+/u, ""));
    if (kind === "previous" || kind === "next") return { kind: "episode", direction: kind };
    return kind ? { kind } : null;
  }
  return positionAction(duration(seek[2]), false, /退|回/u.test(seek[1]));
}
