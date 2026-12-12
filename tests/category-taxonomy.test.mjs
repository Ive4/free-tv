import assert from "node:assert/strict";
import test from "node:test";
import {
  buildCategoryAiPrompt,
  classifyPluginCategories,
  emptyCategoryOverrides,
  inferTypeFromSamples,
  overrideKey,
  parseCategoryAiBackfill,
  rankPluginsForType,
} from "../src/plugins/categoryTaxonomy.ts";

function makePlugin(id, name, extra = {}) {
  return {
    meta: { id, name, version: "1.0.0", protocol: 1, ...(extra.meta || {}) },
    enabled: true,
    status: "ready",
    methods: extra.methods || ["catalog.getCategories", "catalog.list", "media.getDetail", "media.resolvePlayback"],
    endpoint: null,
    revision: "rev-1",
    proxyMode: "default",
    defaultProxyEnabled: false,
    defaultProxyPolicy: "direct",
    ...extra,
  };
}

test("classifies all 8 types cleanly and prevents short from matching series", () => {
  const plugin = makePlugin("comp.site", "综合影院");
  const classified = classifyPluginCategories(plugin, [
    { id: "c1", label: "动作片" },
    { id: "c2", label: "国产剧" },
    { id: "c3", label: "日韩动漫" },
    { id: "c4", label: "爽文短剧" },
    { id: "c5", label: "大陆综艺" },
    { id: "c6", label: "纪录片" },
    { id: "c7", label: "电视直播" },
    { id: "c8", label: "动画电影" },
    { id: "c9", label: "站长私藏" },
  ]);

  const byId = Object.fromEntries(classified.map(item => [item.categoryId, item]));
  assert.deepEqual(byId.c1.types, ["movie"]);
  assert.deepEqual(byId.c1.subTags, ["动作"]);
  assert.deepEqual(byId.c2.types, ["series"]);
  assert.deepEqual(byId.c2.subTags, ["国产"]);
  assert.deepEqual(byId.c3.types, ["anime"]);
  assert.deepEqual(byId.c3.subTags, ["日韩"]);
  assert.deepEqual(byId.c4.types, ["short"]);
  assert.equal(byId.c4.isGeneral, true);
  assert.deepEqual(byId.c5.types, ["variety"]);
  assert.deepEqual(byId.c6.types, ["documentary"]);
  assert.deepEqual(byId.c7.types, ["live"]);
  assert.deepEqual(byId.c8.types, ["movie", "anime"]);
  assert.deepEqual(byId.c9.types, ["other"]);
  assert.equal(byId.c9.confidence, "low");
});

test("fingerprints pure short-drama sites even when labels omit 短剧", () => {
  const shortSite = makePlugin("short.pure", "红果剧场");
  const classified = classifyPluginCategories(shortSite, [
    { id: "s1", label: "女频恋爱" },
    { id: "s2", label: "古装仙侠" },
    { id: "s3", label: "现代都市" },
    { id: "s4", label: "年代穿越" },
    { id: "s5", label: "热播推荐" },
  ]);

  for (const entry of classified) {
    assert.deepEqual(entry.types, ["short"], `Expected ${entry.label} to be short`);
  }
  assert.equal(classified[0].subTags[0], "女频恋爱");
  assert.equal(classified[1].subTags[0], "古装仙侠");
  assert.equal(classified[2].subTags[0], "现代都市");
  assert.equal(classified[3].subTags[0], "年代穿越");
});

test("inherits parentLabel type for 2-level categories and detects sensitive labels", () => {
  const plugin = makePlugin("nested.site", "层级站点");
  const classified = classifyPluginCategories(plugin, [
    {
      id: "movie-root",
      label: "电影",
      children: [
        { id: "m-classic", label: "港台经典" },
        { id: "m-sci", label: "赛博朋克" },
      ],
    },
    { id: "mature-1", label: "伦理片" },
    { id: "mature-2", label: "福利专区" },
    { id: "mature-3", label: "里番" },
    { id: "mature-4", label: "18+精选" },
  ]);

  const byId = Object.fromEntries(classified.map(item => [item.categoryId, item]));
  assert.deepEqual(byId["m-classic"].types, ["movie"]);
  assert.equal(byId["m-classic"].parentLabel, "电影");
  assert.deepEqual(byId["m-sci"].types, ["movie"]);
  assert.equal(byId["mature-1"].mature, true);
  assert.equal(byId["mature-2"].mature, true);
  assert.equal(byId["mature-3"].mature, true);
  assert.equal(byId["mature-4"].mature, true);
  assert.equal(byId["m-classic"].mature, false);
});

test("infers video types passively from MediaItem samples", () => {
  assert.equal(inferTypeFromSamples([
    { id: "1", title: "A", badge: "全100集" },
    { id: "2", title: "B", badge: "更新至88集" },
    { id: "3", title: "C", badge: "全72集" },
  ]), "short");

  assert.equal(inferTypeFromSamples([
    { id: "1", title: "A", badge: "2026-01-01期" },
    { id: "2", title: "B", badge: "第8期" },
    { id: "3", title: "C", badge: "纯享版" },
  ]), "variety");

  assert.equal(inferTypeFromSamples([
    { id: "1", title: "A", badge: "HD1080P" },
    { id: "2", title: "B", badge: "4K蓝光" },
    { id: "3", title: "C", badge: "BD中字" },
  ]), "movie");

  assert.equal(inferTypeFromSamples([
    { id: "1", title: "A", type: "anime" },
    { id: "2", title: "B", type: "anime" },
    { id: "3", title: "C", type: "anime" },
    { id: "4", title: "D" },
  ]), "anime");
});

test("ranks healthier and faster plugins first", () => {
  const fast = makePlugin("p.fast", "Fast", { sourceCheck: { state: "available", checkedAt: 1, durationMs: 120 } });
  const slow = makePlugin("p.slow", "Slow", { sourceCheck: { state: "available", checkedAt: 1, durationMs: 900 } });
  const unchecked = makePlugin("p.new", "New");
  const review = makePlugin("p.rev", "Review", { sourceCheck: { state: "review", checkedAt: 1 } });

  const ranked = rankPluginsForType([review, slow, unchecked, fast], []);
  assert.deepEqual(ranked.map(p => p.meta.id), ["p.fast", "p.slow", "p.new", "p.rev"]);
});

test("builds sanitized AI prompt and parses fenced/object/array backfill JSON", () => {
  const prompt = buildCategoryAiPrompt([
    { pluginId: "p1", pluginName: "站点甲", categoryId: "c1", label: "A区精选" },
  ]);
  assert.match(prompt, /p1::c1/);
  assert.doesNotMatch(prompt, /http/i);
  assert.doesNotMatch(prompt, /cookie/i);

  const key1 = overrideKey("p1", "c1");
  const key2 = overrideKey("p1", "c2");
  const validKeys = new Set([key1, key2]);

  const parsedObj = parseCategoryAiBackfill(
    "说明文字\n```json\n{\"p1::c1\": [\"documentary\"], \"p1::c2\": \"exclude\", \"unknown::x\": [\"movie\"]}\n```",
    validKeys,
  );
  assert.equal(parsedObj.appliedCount, 2);
  assert.equal(parsedObj.ignoredCount, 1);
  assert.deepEqual(parsedObj.entries[key1], ["documentary"]);
  assert.equal(parsedObj.entries[key2], "exclude");

  const parsedArr = parseCategoryAiBackfill(
    JSON.stringify([{ pluginId: "p1", categoryId: "c1", type: "anime" }]),
    validKeys,
  );
  assert.deepEqual(parsedArr.entries[key1], ["anime"]);

  const overrides = { ...emptyCategoryOverrides(), categories: parsedArr.entries };
  const overridden = classifyPluginCategories(makePlugin("p1", "站点甲"), [{ id: "c1", label: "A区精选" }], overrides);
  assert.deepEqual(overridden[0].types, ["anime"]);
  assert.equal(overridden[0].overrideApplied, true);
});
