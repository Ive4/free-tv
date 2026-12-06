import assert from "node:assert/strict";
import { test } from "node:test";
import { parseRemoteIntent } from "../src/remote/intent.ts";

test("search keeps the title users actually said", () => {
  for (const phrase of ["我想看火影忍者", "帮我找一下火影忍者", "能帮我搜一搜 火影忍者 吗？"]) {
    assert.deepEqual(parseRemoteIntent(phrase), { kind: "search", query: "火影忍者" });
  }
  assert.deepEqual(parseRemoteIntent("搜索《Next Episode ２》"), {
    kind: "search", query: "Next Episode ２",
  });
});

test("player commands return the intended action and amount", () => {
  const cases = [
    ["先暂停一下", { kind: "pause" }],
    ["继续播吧", { kind: "resume" }],
    ["往前快进三十秒", { kind: "seek", seconds: 30 }],
    ["帮我往回退一分钟", { kind: "seek", seconds: -60 }],
    ["切到下一集", { kind: "episode", direction: "next" }],
    ["上一集", { kind: "episode", direction: "previous" }],
    ["我想打开选集", { kind: "episodes" }],
    ["换个片源", { kind: "sources" }],
  ];
  for (const [phrase, action] of cases) assert.deepEqual(parseRemoteIntent(phrase), action, phrase);
});

test("ambiguous, negated and compound statements require editing", () => {
  for (const phrase of ["不要暂停", "暂停然后播放下一集", "我想看", "继续还是暂停", "挺好看的", "快进零秒", "快进9999小时"]) {
    assert.equal(parseRemoteIntent(phrase), null, phrase);
  }
});

test("the local model recognizes paraphrases outside the fixed command rules", () => {
  assert.deepEqual(parseRemoteIntent("让电视先暂停播放"), { kind: "pause" });
  assert.deepEqual(parseRemoteIntent("把上一个分集切出来"), { kind: "episode", direction: "previous" });
  assert.deepEqual(parseRemoteIntent("能不能在电视上显示分集列表"), { kind: "episodes" });
  assert.equal(parseRemoteIntent("播放暂停的时候我也不需要换源"), null);
});

test("English and mixed speech drive the same remote actions", () => {
  const cases = [
    ["Please search for The Last of Us.", { kind: "search", query: "The Last of Us" }],
    ["搜索 Arcane.", { kind: "search", query: "Arcane" }],
    ["Pause playback.", { kind: "pause" }],
    ["Resume playback.", { kind: "resume" }],
    ["Play the next episode.", { kind: "episode", direction: "next" }],
    ["Previous episode.", { kind: "episode", direction: "previous" }],
    ["Show episodes.", { kind: "episodes" }],
    ["Switch sources.", { kind: "sources" }],
    ["Fast forward thirty-five seconds.", { kind: "seek", seconds: 35 }],
    ["Go back one minute.", { kind: "seek", seconds: -60 }],
  ];
  for (const [phrase, action] of cases) assert.deepEqual(parseRemoteIntent(phrase), action, phrase);
  for (const phrase of ["Don't pause.", "Pause and resume.", "Search for Batman and then pause.", "Fast forward 0 seconds."]) {
    assert.equal(parseRemoteIntent(phrase), null, phrase);
  }
});

test("spoken episodes and positions target the current playback", () => {
  const cases = [
    ["看下一集", { kind: "episode", direction: "next" }],
    ["看第八集", { kind: "jumpEpisode", episode: 8 }],
    ["播放第二季第三集", { kind: "jumpEpisode", season: 2, episode: 3 }],
    ["看第12.5集", { kind: "jumpEpisode", episode: 12.5 }],
    ["Play episode three of season two", { kind: "jumpEpisode", season: 2, episode: 3 }],
    ["快进两分三十秒", { kind: "seek", seconds: 150 }],
    ["退回一分半", { kind: "seek", seconds: -90 }],
    ["刚才没听清，倒回十秒", { kind: "seek", seconds: -10 }],
    ["Rewind one minute and thirty seconds", { kind: "seek", seconds: -90 }],
    ["跳到十二分三十秒", { kind: "seekTo", seconds: 750 }],
    ["跳到 1:02:03", { kind: "seekTo", seconds: 3723 }],
    ["这集从头播", { kind: "restart" }],
    ["回到开头", { kind: "seekTo", seconds: 0 }],
    ["搜索《第八集》", { kind: "search", query: "第八集" }],
    ["看《第十二秒》", { kind: "search", query: "第十二秒" }],
  ];
  for (const [phrase, action] of cases) assert.deepEqual(parseRemoteIntent(phrase), action, phrase);
  for (const phrase of ["快进两分十秒三分", "快进一小时多十秒", "跳到 1:99", "别切下一集"]) {
    assert.equal(parseRemoteIntent(phrase), null, phrase);
  }
});

test("viewing commands distinguish settings, history, status, and library additions", () => {
  const cases = [
    ["切到一点五倍", { kind: "setRate", rate: 1.5 }],
    ["恢复正常速度", { kind: "setRate", rate: 1 }],
    ["Set playback speed to 1.25x", { kind: "setRate", rate: 1.25 }],
    ["打开中文字幕", { kind: "setSubtitle", mode: "zh" }],
    ["关字幕", { kind: "setSubtitle", mode: "off" }],
    ["打开字幕", { kind: "setSubtitle", mode: "on" }],
    ["静音", { kind: "setMuted", muted: true }],
    ["恢复声音", { kind: "setMuted", muted: false }],
    ["接着看上次那部", { kind: "resumeHistory" }],
    ["接着看《繁花》", { kind: "resumeHistory", title: "繁花" }],
    ["跳过片头", { kind: "skipIntro" }],
    ["这一集播完就停", { kind: "setAutoNext", enabled: false }],
    ["继续连播", { kind: "setAutoNext", enabled: true }],
    ["这集还剩多久", { kind: "playbackStatus", query: "remaining" }],
    ["我看到第几集了", { kind: "playbackStatus", query: "episode" }],
    ["收藏这部", { kind: "favorite" }],
    ["追更这部", { kind: "track" }],
  ];
  for (const [phrase, action] of cases) assert.deepEqual(parseRemoteIntent(phrase), action, phrase);
  for (const phrase of ["不要静音", "我想知道怎么追更这部", "切到三倍速", "收藏这部然后追更"]) {
    assert.equal(parseRemoteIntent(phrase), null, phrase);
  }
});
