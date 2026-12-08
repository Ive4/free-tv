const index = "__SOURCE_INDEX__";
const base = "__BASE_URL__";
export const meta = {
  id: "__SOURCE_ID__",
  name: "聚合片源 " + index,
  version: "1.0.0",
  protocol: 1,
  allowInsecureHttp: true,
  defaultHeaders: index === "00" ? { "X-Fixture-Token": "local-fixture" } : undefined,
};

function item(id) {
  return { id, title: id, type: "movie" };
}

function firstPage(query) {
  return Array.from({ length: 18 }, (_, number) => item(`${query} · ${number}`));
}

export default function (hg) {
  return {
    search: {
      async search({ query, cursor }) {
        if (query === "同名结果") {
          if (index === "00") return { items: [
            item("延迟到达"),
            { ...item("慢源作品"), title: "同名作品", cover: base + "/cover.svg?aggregate=late" },
          ], next: null };
          if (index === "01") return { items: [
            { ...item("快源作品"), title: "同名作品" },
            item("保留焦点"),
          ], next: null };
          return { items: [], next: null };
        }
        if (query === "单源综合分页" || query === "空字符串游标" || query === "all 片源分页") {
          const next = query === "空字符串游标" ? "" : "opaque:next";
          return { items: cursor === undefined ? firstPage(query) : [item(query + " · 下一页")], next };
        }
        if (query === "混合查询" && index === "00") {
          await new Promise(resolve => setTimeout(resolve, 120));
        }
        if (query === "全空查询" || (query === "混合查询" && index === "02")) {
          return { items: [], next: null };
        }
        if (query === "全失败查询" || (query === "混合查询" && index === "03")) {
          if (index !== "03" || !await hg.storage.get("failed:" + query)) {
            await hg.storage.set("failed:" + query, true);
            throw new hg.PluginError("UPSTREAM_ERROR", "虚构聚合搜索失败");
          }
        }
        const first = item(`${query} · ${index}`);
        if (cursor === "opaque:next") {
          return { items: [first, item(`${first.id} · 下一页`)], next: cursor };
        }
        return {
          items: [first],
          next: index === "01" && (query === "混合查询" || query === "分栏分页") ? "opaque:next" : null,
        };
      },
    },
    catalog: {
      getCategories() { return [{ id: "empty-cursor", label: "空游标分类" }]; },
      list({ cursor }) {
        return { items: cursor === "" ? [item("空游标分类 · 下一页")] : firstPage("空游标分类"), next: "" };
      },
    },
    media: {
      getDetail({ id }) {
        return { ...item(id), playlists: [{ id: "main", episodes: [{ id: "movie", index: 1 }] }] };
      },
      resolvePlayback() {
        return { streams: [{ url: base + "/clip.mp4", format: "progressive", headers: { "X-Fixture-Token": "local-fixture" } }] };
      },
    },
  };
}
