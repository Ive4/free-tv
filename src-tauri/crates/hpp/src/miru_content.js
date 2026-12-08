function createMiruSource(hg, ExtensionType, webSite, settings, responseUrl, httpUrl, headers) {
  let source = new ExtensionType();
  let loading;
  if (typeof source.detail !== "function" || typeof source.watch !== "function") {
    throw new hg.PluginError("INVALID_ARGUMENT", "Miru 影视扩展需要实现 detail 和 watch");
  }

  function ready() {
    loading ??= Promise.resolve().then(async () => {
      await source.load?.();
      return source;
    }).catch(error => {
      loading = undefined;
      settings.clear();
      throw error;
    });
    return loading;
  }

  const text = value => typeof value === "string" ? value.trim() : "";
  const digest = value => hg.codec.hexEncode(hg.crypto.digest("sha256", JSON.stringify(value)));
  const nonempty = value => typeof value === "string" && !!value.trim() && !/[\x00-\x1f\x7f]/.test(value) && value.length <= 8192;

  // Miru passes locators unchanged to detail/watch, even when they are opaque tokens.
  // Only locators exceeding the HPP ID budget need a persistent lookup.
  async function locatorId(locator) {
    if (hg.codec.utf8Encode(locator).length <= 254) return `u:${locator}`;
    const id = `h:${digest(locator)}`;
    const key = `miru.locator.${id}`;
    if ((await hg.storage.get(key)) === undefined) await hg.storage.set(key, locator);
    return id;
  }

  async function locator(id) {
    if (id.startsWith("u:") && nonempty(id.slice(2))) return id.slice(2);
    if (/^h:[\da-f]{64}$/.test(id)) {
      const value = await hg.storage.get(`miru.locator.${id}`);
      if (value !== undefined) return value;
    }
    throw new hg.PluginError("NOT_FOUND", "Miru 内容标识已失效");
  }

  function mediaHeaders(value, target) {
    const result = headers(value);
    if (value == null) {
      const referer = httpUrl(responseUrl());
      if (referer) {
        referer.hash = "";
        result.referer = referer.origin === target.origin ? referer.href : `${referer.origin}/`;
      }
    }
    delete result["miru-url"];
    return result;
  }

  function cover(item) {
    const url = httpUrl(item?.cover, responseUrl());
    return url && { url: url.href, headers: mediaHeaders(item.headers, url) };
  }

  async function pageResult(cursor, getRows) {
    const [rawPage = "1", previous] = cursor?.split(":") ?? [];
    const page = Number(rawPage);
    if (!Number.isSafeInteger(page) || page < 1) throw new hg.PluginError("INVALID_ARGUMENT", "Miru 分页游标无效");
    const rows = await getRows(page);
    if (!Array.isArray(rows)) throw new hg.PluginError("UPSTREAM_CHANGED", "Miru 列表没有返回有效数组");
    const items = [];
    const ids = new Set();
    for (const row of rows) {
      const title = text(row?.title);
      if (!title || !nonempty(row?.url)) continue;
      const id = await locatorId(row.url);
      if (ids.has(id)) continue;
      ids.add(id);
      items.push({ id, title, cover: cover(row), badge: text(row.update) || undefined });
      if (items.length === 100) break;
    }
    if (rows.length && !items.length) throw new hg.PluginError("UPSTREAM_CHANGED", "Miru 列表没有有效条目");
    const fingerprint = digest([...ids].sort());
    if (fingerprint === previous) return { items: [], next: null };
    return { items, next: items.length ? `${page + 1}:${fingerprint}` : null };
  }

  async function latest({ cursor }) {
    const extension = await ready();
    return pageResult(cursor, page => extension.latest(page));
  }

  async function detail(id) {
    const extension = await ready();
    const work = await extension.detail(await locator(id));
    const title = text(work?.title);
    if (!title) throw new hg.PluginError("UPSTREAM_CHANGED", "Miru 详情缺少标题");
    const playlists = [];
    const groupCounts = new Map();
    for (const group of Array.isArray(work.episodes) ? work.episodes : []) {
      if (!Array.isArray(group?.urls)) continue;
      const label = text(group.title);
      const episodes = [];
      const ids = new Set();
      for (const episode of group.urls) {
        if (!nonempty(episode?.url)) continue;
        const id = await locatorId(episode.url);
        if (ids.has(id)) continue;
        ids.add(id);
        const label = text(episode.name);
        const number = Number(label.match(/^(?:第\s*)?(\d+(?:\.\d+)?)(?:\s*集)?$/)?.[1]);
        episodes.push({ id, label: label || undefined, index: episodes.length + 1, episodeNumber: Number.isFinite(number) ? number : undefined });
        if (episodes.length === 5000) break;
      }
      if (!episodes.length) continue;
      const occurrence = groupCounts.get(label) ?? 0;
      groupCounts.set(label, occurrence + 1);
      playlists.push({ id: digest([label, occurrence]), label: label || undefined, episodes });
      if (playlists.length === 20) break;
    }
    if (!playlists.length) throw new hg.PluginError("UPSTREAM_CHANGED", "Miru 详情没有可用分集");
    return { id, title, cover: cover(work), description: text(work.desc) || undefined, playlists };
  }

  async function watch(episodeId) {
    const extension = await ready();
    const result = await extension.watch(await locator(episodeId));
    if (result?.type === "torrent" || /^magnet:/i.test(result?.url ?? "")) {
      if (/^magnet:/i.test(result.url ?? "")) return { streams: [{ kind: "torrent", url: result.url }] };
      const source = httpUrl(result.url, responseUrl());
      if (!source) throw new hg.PluginError("UPSTREAM_CHANGED", "Miru 种子地址无效");
      return { streams: [{ kind: "torrent", url: source.href, headers: mediaHeaders(result.headers, source) }] };
    }
    const url = httpUrl(result?.url, responseUrl());
    if (!url) throw new hg.PluginError("UPSTREAM_CHANGED", "Miru 播放结果缺少有效地址");
    const path = url.pathname.toLowerCase();
    const format = result.type === "hls" || path.endsWith(".m3u8") ? "hls"
      : result.type === "mp4" || path.endsWith(".mp4") ? "progressive" : undefined;
    if (!format) throw new hg.PluginError("UNSUPPORTED", "Miru 播放格式不受支持");
    const requestHeaders = mediaHeaders(result.headers, url);
    const subtitles = [];
    for (const subtitle of Array.isArray(result.subtitles) ? result.subtitles : []) {
      const address = httpUrl(subtitle?.url, url.href);
      const format = address?.pathname.toLowerCase().match(/\.(vtt|srt)$/)?.[1];
      if (!format) continue;
      const subtitleHeaders = { ...requestHeaders };
      if (address.origin !== url.origin) {
        delete subtitleHeaders.cookie;
        delete subtitleHeaders.authorization;
      }
      Object.assign(subtitleHeaders, headers(subtitle.headers));
      delete subtitleHeaders["miru-url"];
      subtitles.push({ url: address.href, format, language: text(subtitle.language) || undefined, label: text(subtitle.title) || undefined, headers: subtitleHeaders });
    }
    return { streams: [{ url: url.href, format, headers: requestHeaders }], subtitles };
  }

  function options(values) {
    return Object.entries(values ?? {}).map(([id, label]) => ({ id, label: String(label) }));
  }

  async function searchFilters() {
    const extension = await ready();
    const filters = await extension.createFilter();
    return Object.entries(filters ?? {}).flatMap(([id, value]) => value?.options ? [{
      id, label: text(value.title) || id, options: options(value.options), multiple: value.max > 1,
    }] : []);
  }

  const settingsAction = {
    async getActions() {
      const extension = await ready();
      const fields = [];
      for (const [key, setting] of settings) {
        const choices = setting.type === "toggle" ? [{ value: "true", label: "开" }, { value: "false", label: "关" }]
          : setting.type === "radio" ? options(setting.options).map(({ id, label }) => ({ value: id, label })) : [];
        fields.push({ key, label: text(setting.title) || key, value: await extension.getSetting(key),
          ...(choices.length ? { type: "select", options: choices } : { type: "text" }) });
      }
      return fields.length ? [{ id: "miru.settings", label: "扩展设置", form: { fields } }] : [];
    },
    async submit({ actionId, values }) {
      if (actionId !== "miru.settings") throw new hg.PluginError("INVALID_ARGUMENT", "未知 Miru 操作");
      await ready();
      await hg.storage.set("miru.settings", Object.fromEntries(Object.entries(values).filter(([key]) => settings.has(key))));
      settings.clear();
      source = new ExtensionType();
      loading = undefined;
      return { status: "ok" };
    },
  };

  return {
    ...(typeof source.latest === "function" && {
      home: {
        async getSections() {
          const { items, next } = await latest({});
          return { items: [{ id: "latest", title: "最近更新", layout: "row", items, more: next !== null }], next: null };
        },
        listSection: latest,
      },
      catalog: { getCategories: () => [{ id: "latest", label: "最近更新" }], list: latest },
    }),
    ...(typeof source.search === "function" && { search: {
      async search({ query, cursor, filters }) {
        const extension = await ready();
        const spec = await extension.createFilter?.();
        const defaults = Object.fromEntries(Object.entries(spec ?? {}).flatMap(([id, value]) =>
          typeof value?.default === "string" ? [[id, [value.default]]] : []));
        return pageResult(cursor, page => extension.search(query, page, { ...defaults, ...filters }));
      },
      ...(typeof source.createFilter === "function" && { getFilters: searchFilters }),
    } }),
    ...(typeof source.load === "function" && { ui: settingsAction }),
    media: { getDetail: ({ id }) => detail(id), resolvePlayback: ({ episodeId }) => watch(episodeId) },
    dispose() { source.unload?.(); },
  };
}
