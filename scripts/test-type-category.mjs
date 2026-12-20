import assert from "node:assert/strict";
import { openSettings } from "./frontend-navigation.mjs";

const COMP_PLUGIN = `export const meta = {
  id: "fixture.type-comp",
  name: "综合影视甲",
  version: "1.0.0",
  protocol: 1,
};
export default () => ({
  catalog: {
    getCategories() {
      return [
        { id: "mov", label: "电影" },
        { id: "ser", label: "国产剧" },
        { id: "short", label: "爽文短剧" },
        { id: "eth", label: "伦理片" },
      ];
    },
    list({ categoryId }) {
      const map = {
        mov: [{ id: "m1", title: "隐秘映画", year: 2026, type: "movie" }],
        ser: [{ id: "s1", title: "长河岁月", year: 2025, type: "series", tags: ["国产剧", "悬疑"] }],
        short: [{ id: "d1", title: "霸总归来", year: 2026, type: "short", badge: "全90集" }],
        eth: [{ id: "e1", title: "午夜禁忌", year: 2024, type: "other" }],
      };
      return { items: map[categoryId] || [], next: null };
    },
  },
  search: {
    search({ query }) {
      const items = [
        { id: "m1", title: "隐秘映画", year: 2026, type: "movie" },
        { id: "s1", title: "长河岁月", year: 2025, type: "series", tags: ["国产剧", "悬疑"] },
        { id: "d1", title: "霸总归来", year: 2026, type: "short", badge: "全90集" },
      ].filter(item => item.title.includes(query) || item.tags?.some(tag => tag.includes(query)));
      return { items, next: null };
    },
  },
  media: {
    getDetail({ id }) {
      const details = {
        s1: { id: "s1", title: "长河岁月", year: 2025, type: "series", tags: ["国产剧", "悬疑"] },
      };
      return { ...(details[id] || { id, title: id }), playlists: [{ id: "main", episodes: [{ id: "ep1", index: 1 }] }] };
    },
    resolvePlayback() {
      return { streams: [{ url: "https://media.example/video.mp4", format: "progressive" }] };
    },
  },
});`;

const PURE_SHORT_PLUGIN = `export const meta = {
  id: "fixture.type-short-pure",
  name: "甜蜜小剧场",
  version: "1.0.0",
  protocol: 1,
};
export default () => ({
  catalog: {
    getCategories() {
      return [
        { id: "nv", label: "女频恋爱" },
        { id: "gu", label: "古装仙侠" },
        { id: "du", label: "现代都市" },
      ];
    },
    list({ categoryId }) {
      const map = {
        nv: [
          { id: "p1", title: "霸总归来", year: 2026, type: "short", badge: "全90集" },
          { id: "p2", title: "凤临天下", year: 2026, type: "short", badge: "全80集", tags: ["甜宠"] },
        ],
        gu: [{ id: "p3", title: "仙途逆袭", year: 2026, type: "short" }],
        du: [{ id: "p4", title: "都市奇缘", year: 2026, type: "short" }],
      };
      return { items: map[categoryId] || [], next: null };
    },
  },
  media: {
    getDetail({ id }) {
      return { id, title: id, playlists: [{ id: "main", episodes: [{ id: "ep1", index: 1 }] }] };
    },
    resolvePlayback() {
      return { streams: [{ url: "https://media.example/short.mp4", format: "progressive" }] };
    },
  },
});`;

const ANIME_WEIRD_PLUGIN = `export const meta = {
  id: "fixture.type-anime",
  name: "奇异综合源",
  version: "1.0.0",
  protocol: 1,
};
export default () => ({
  catalog: {
    getCategories() {
      return [
        { id: "mov2", label: "电影" },
        { id: "ani", label: "日韩动漫" },
        { id: "weird", label: "A区精选" },
      ];
    },
    list({ categoryId }) {
      if (categoryId === "mov2") {
        return { items: [{ id: "m2", title: "奇异电影", year: 2025, type: "movie" }], next: null };
      }
      if (categoryId === "ani") {
        return { items: [{ id: "a1", title: "异世界物语", year: 2026, type: "anime" }], next: null };
      }
      if (categoryId === "weird") {
        return { items: [{ id: "w1", title: "深海探秘录", year: 2025 }], next: null };
      }
      return { items: [], next: null };
    },
  },
  media: {
    getDetail({ id }) {
      return { id, title: id, playlists: [{ id: "main", episodes: [{ id: "ep1", index: 1 }] }] };
    },
    resolvePlayback() {
      return { streams: [{ url: "https://media.example/anime.mp4", format: "progressive" }] };
    },
  },
});`;

const LIVE_PLUGIN = `export const meta = {
  id: "fixture.type-live",
  name: "测试直播台",
  version: "1.0.0",
  protocol: 1,
};
export default () => ({
  live: {
    getGroups() {
      return [{ id: "g1", label: "高清频道" }];
    },
    listChannels() {
      return { items: [{ id: "ch1", name: "测试频道 1", groupId: "g1" }], next: null };
    },
    resolve() {
      return { streams: [{ url: "https://media.example/live.m3u8", format: "hls", live: true }] };
    },
  },
});`;

export async function testTypeCategory({ page, dispatch, report, rail }) {
  for (const code of [COMP_PLUGIN, PURE_SHORT_PLUGIN, ANIME_WEIRD_PLUGIN, LIVE_PLUGIN]) {
    const result = await dispatch({ action: "import", params: { code } });
    assert(result.ok && result.value.status === "ready", JSON.stringify(result));
  }

  await page.reload();
  await rail.getByRole("button", { name: "分类", exact: true }).click();
  await page.getByRole("region", { name: "分类片源", exact: true }).waitFor();

  await openSettings(page);
  const categoryModeSelect = page.getByLabel("分类方式", { exact: true });
  assert.equal(await categoryModeSelect.inputValue(), "source");
  await categoryModeSelect.selectOption("type");
  await page.reload();

  await openSettings(page);
  assert.equal(await page.getByLabel("分类方式", { exact: true }).inputValue(), "type");

  await rail.getByRole("button", { name: "分类", exact: true }).click();
  const typeNav = page.getByRole("navigation", { name: "视频类型", exact: true });
  await typeNav.waitFor();

  // Switch to 短剧: verifies pure short-drama site fingerprinting, cross-source merge, and mature exclusion.
  await typeNav.getByRole("button", { name: /短剧/ }).click();
  await page.getByRole("button", { name: /霸总归来/ }).waitFor();
  await page.reload();
  await rail.getByRole("button", { name: "分类", exact: true }).click();
  await typeNav.waitFor();
  assert.equal(await typeNav.getByRole("button", { name: /短剧/ }).getAttribute("aria-pressed"), "true");
  await page.getByRole("button", { name: /霸总归来/ }).waitFor();
  await page.getByRole("button", { name: /凤临天下/ }).waitFor();
  const mergedCardText = await page.getByRole("button", { name: /霸总归来/ }).innerText();
  assert(mergedCardText.includes("2 个来源"), `Expected merged card to indicate 2 sources, got: ${mergedCardText}`);
  assert.equal(await page.getByRole("button", { name: /午夜禁忌/ }).count(), 0, "Mature category must be excluded by default");

  await page.getByRole("button", { name: /霸总归来/ }).click();
  await page.getByRole("heading", { name: "选择内容来源", exact: true }).waitFor();
  await page.getByRole("button", { name: /综合影视甲 · 霸总归来/ }).waitFor();
  await page.getByRole("button", { name: /甜蜜小剧场 · 霸总归来/ }).waitFor();
  await page.locator(".hpp-source-choice").getByRole("button", { name: "关闭", exact: true }).click();

  // Verify 直播 capability entry.
  await typeNav.getByRole("button", { name: /直播/ }).click();
  await page.getByRole("button", { name: /直播 · 测试直播台/ }).waitFor();

  // Verify 其它 does not leak mature content either.
  await typeNav.getByRole("button", { name: /其它/ }).click();
  await page.getByRole("button", { name: /深海探秘录/ }).waitFor();
  assert.equal(await page.getByRole("button", { name: /午夜禁忌/ }).count(), 0, "Mature category must remain hidden in 其它");

  // Verify global category search (查找栏目) drills into A区精选.
  const searchBox = page.getByRole("searchbox", { name: "查找栏目", exact: true });
  await searchBox.fill("A区");
  await page.getByRole("listitem").filter({ hasText: "A区精选" }).click();
  await page.getByRole("heading", { name: "奇异综合源 · A区精选", exact: true }).waitFor();
  await page.getByRole("button", { name: /深海探秘录/ }).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();
  await page.getByRole("button", { name: "清除", exact: true }).click();

  // Verify AI JSON backfill reclassifies A区精选 to 纪录片.
  await typeNav.getByRole("button", { name: /其它/ }).click();
  await page.getByRole("button", { name: /^整理/ }).click();
  const organizeDialog = page.getByRole("dialog", { name: "分类整理", exact: true });
  await organizeDialog.waitFor();
  await organizeDialog.getByRole("textbox", { name: "AI 归类 JSON", exact: true }).fill(
    JSON.stringify({ "fixture.type-anime::weird": ["documentary"] }),
  );
  await organizeDialog.getByRole("button", { name: "应用归类", exact: true }).click();
  await organizeDialog.getByText(/已应用 1 条归类/).waitFor();
  await organizeDialog.getByRole("button", { name: "关闭分类整理", exact: true }).click();
  await organizeDialog.waitFor({ state: "hidden" });

  await typeNav.getByRole("button", { name: /纪录片/ }).click();
  await page.getByRole("button", { name: /深海探秘录/ }).waitFor();

  // Verify clicking a category tag inside work details in type mode enters that category.
  await typeNav.getByRole("button", { name: /剧集/ }).click();
  await page.getByRole("button", { name: /长河岁月/ }).click();
  const detailDialog = page.getByRole("dialog", { name: "作品详情", exact: true });
  await detailDialog.waitFor();
  await detailDialog.getByRole("button", { name: "进入分类 剧集", exact: true }).waitFor();
  await detailDialog.getByRole("button", { name: "进入分类 国产剧", exact: true }).click();
  await detailDialog.waitFor({ state: "hidden" });
  await page.getByRole("heading", { name: "综合影视甲 · 国产剧", exact: true }).waitFor();
  await page.getByRole("button", { name: /长河岁月/ }).waitFor();
  await page.getByRole("button", { name: "返回", exact: true }).click();

  // Verify clicking a MediaType chip from work details in type mode switches to that type.
  await typeNav.getByRole("button", { name: /短剧/ }).click();
  await page.getByRole("button", { name: /凤临天下/ }).click();
  await detailDialog.waitFor();
  await detailDialog.getByRole("button", { name: "进入分类 短剧", exact: true }).click();
  await detailDialog.waitFor({ state: "hidden" });
  assert.equal(await typeNav.getByRole("button", { name: /短剧/ }).getAttribute("aria-pressed"), "true");

  // Switch back to classic source-based category mode in Settings.
  await openSettings(page);
  await page.getByLabel("分类方式", { exact: true }).selectOption("source");
  await rail.getByRole("button", { name: "分类", exact: true }).click();
  await page.getByRole("region", { name: "分类片源", exact: true }).waitFor();

  // Verify clicking a category tag inside work details from Search switches to source category mode.
  await rail.getByRole("button", { name: "搜索", exact: true }).click();
  const globalSearch = page.getByRole("textbox", { name: "搜索所有插件", exact: true });
  await globalSearch.fill("长河岁月");
  await globalSearch.press("Enter");
  await page.getByRole("button", { name: /长河岁月/ }).first().click();
  await detailDialog.waitFor();
  await detailDialog.getByRole("button", { name: "进入分类 国产剧", exact: true }).click();
  await detailDialog.waitFor({ state: "hidden" });
  assert.equal(await rail.getByRole("button", { name: "分类", exact: true }).getAttribute("aria-current"), "page");
  await page.getByRole("heading", { name: "国产剧", exact: true }).waitFor();
  assert.equal(await page.getByRole("navigation", { name: "分类目录" }).getByRole("button", { name: "国产剧", exact: true }).getAttribute("aria-pressed"), "true");
  await page.getByRole("button", { name: /长河岁月/ }).click();
  await detailDialog.waitFor();
  await detailDialog.getByRole("button", { name: "进入分类 悬疑", exact: true }).click();
  await detailDialog.waitFor({ state: "hidden" });
  await page.getByRole("heading", { name: "搜索 · 悬疑", exact: true }).waitFor();
  await page.getByRole("button", { name: /长河岁月/ }).waitFor();
  await page.getByRole("button", { name: "返回分类", exact: true }).click();
  await page.getByRole("heading", { name: "国产剧", exact: true }).waitFor();

  report.passed.push("Type-based category mode switches cleanly in settings, aggregates pure short-drama sites, excludes mature categories, supports cross-source search and AI backfill, and preserves source mode; detail category chips enter matching categories in both modes");
}
