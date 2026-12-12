const MAX_URL_BYTES = 8192;
const MAX_PAGE_ITEMS = 100;
const MAX_RECENT_BYTES = 224 * 1024;
const MAX_PLAYLISTS = 20;
const MAX_EPISODES = 5000;
const MAX_SELECTOR_LENGTH = 4096;

const text = value => typeof value === "string" ? value.trim() : "";
const scalar = value => ["string", "number", "boolean"].includes(typeof value) ? String(value).trim() : "";
const displayText = value => [...value.slice(0, 400)].slice(0, 200).join("");
const recordSize = entry => JSON.stringify(entry).length * 3 + 1;

function httpUrl(input, base) {
  if (!input || input.length > MAX_URL_BYTES || /[\x00-\x1f\x7f]/.test(input)) return;
  try {
    const url = new URL(input, base);
    if (["https:", "http:"].includes(url.protocol) && !url.username && !url.password && url.href.length <= MAX_URL_BYTES) {
      return url;
    }
  } catch {
    return;
  }
}

function episodeUrl(input, base, relativeTo = base.href) {
  const url = httpUrl(input, relativeTo);
  if (!url) return;
  if (url.hostname === base.hostname && url.port === base.port && url.protocol !== base.protocol) {
    url.protocol = base.protocol;
  }
  if (url.pathname.length > 1 && url.pathname.endsWith("/")) {
    url.pathname = url.pathname.replace(/\/+$/, "") || "/";
  }
  return url;
}

function compileJsonPath(hg, expression, field) {
  const invalid = () => new hg.PluginError("UNSUPPORTED", "不支持的 Kazumi JSONPath：" + field);
  if (typeof expression !== "string" || !expression.startsWith("$") || expression.length > MAX_SELECTOR_LENGTH) {
    throw invalid();
  }
  const token = /(?:\.([\w$-]+)|\[\s*(?:(\*)|(\d+)|("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'))\s*\])/y;
  const selectors = [];
  let offset = 1;
  while (offset < expression.length) {
    token.lastIndex = offset;
    const match = token.exec(expression);
    if (!match) throw invalid();
    offset = token.lastIndex;
    const [, name, wildcard, index, quoted] = match;
    if (name !== undefined) selectors.push(name);
    else if (wildcard) selectors.push(null);
    else if (index !== undefined) selectors.push(Number(index));
    else {
      try {
        const key = quoted[0] === '"' ? quoted : '"' + quoted.slice(1, -1).replace(/\\'|\\.|"/g, part => {
          if (part === "\\'") return "'";
          return part === '"' ? '\\"' : part;
        }) + '"';
        selectors.push(JSON.parse(key));
      } catch {
        throw invalid();
      }
    }
  }
  return selectors;
}

function jsonPath(document, selectors) {
  let matches = [document];
  for (const selector of selectors) {
    const next = [];
    for (const value of matches) {
      if (value === null || typeof value !== "object") continue;
      if (selector === null) {
        for (const child of Object.values(value)) next.push(child);
      } else if (Array.isArray(value) === (typeof selector === "number") && Object.hasOwn(value, selector)) {
        next.push(value[selector]);
      }
    }
    matches = next;
  }
  return matches;
}

function template(hg, value, vars, encode = false) {
  return value.replace(/(?<![A-Za-z0-9_])@([A-Za-z_][A-Za-z0-9_]*)/g, (_, name) => {
    if (!Object.hasOwn(vars, name)) throw new hg.PluginError("UPSTREAM_CHANGED", "Kazumi 模板缺少变量 @" + name);
    const replacement = vars[name] == null ? "" : String(vars[name]);
    return encode ? encodeURIComponent(replacement) : replacement;
  });
}

function render(hg, value, vars) {
  if (typeof value === "string") {
    const exact = /^@([A-Za-z_][A-Za-z0-9_]*)$/.exec(value);
    if (exact && Object.hasOwn(vars, exact[1])) return vars[exact[1]];
    return template(hg, value, vars);
  }
  if (Array.isArray(value)) return value.map(item => render(hg, item, vars));
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, render(hg, item, vars)]));
  }
  return value;
}

function renderFields(hg, fields, vars) {
  return Object.fromEntries(Object.entries(fields ?? {}).map(([name, value]) => [
    template(hg, name, vars), String(render(hg, value, vars) ?? ""),
  ]));
}

function mediaFormat(url) {
  if (/\.m3u8$/i.test(url.pathname)) return "hls";
  if (/\.mp4$/i.test(url.pathname)) return "progressive";
}

function occurrence(counts, key) {
  const count = counts.get(key) ?? 0;
  counts.set(key, count + 1);
  return count;
}

export default function (hg) {
  const base = httpUrl(text(rule.baseURL));
  const searchApi = rule.searchMode === "api" ? rule.searchApiConfig : undefined;
  const chapterApi = rule.chapterMode === "api" ? rule.chapterApiConfig : undefined;
  const xp = (field, fallback) => compileXPath(hg, text(rule[field]) || fallback, field);
  const jp = (config, field, fallback) => compileJsonPath(hg, config[field] ?? fallback, field);
  const searchPaths = searchApi ? {
    list: jp(searchApi, "listPath", "$.data[*]"),
    name: jp(searchApi, "namePath", "$.name"),
    source: jp(searchApi, "sourcePath", "$.url"),
  } : { list: xp("searchList"), name: xp("searchName"), source: xp("searchResult") };
  const catalog = rule.hghubCatalog;
  const catalogIsApi = catalog?.mode === "api";
  const catalogPaths = {};
  const catalogCategories = new Map(catalog?.categories.map(category => [category.id, category]));
  if (catalog) {
    const compile = catalogIsApi ? compileJsonPath : compileXPath;
    for (const [key, field] of [
      ["list", "listPath"], ["name", "namePath"], ["source", "sourcePath"], ["cover", "coverPath"],
      catalogIsApi ? ["total", "totalPath"] : ["next", "nextPath"],
    ]) {
      if (catalog[field] !== undefined) {
        catalogPaths[key] = compile(hg, catalog[field], "hghubCatalog." + field);
      }
    }
  }
  const delimited = chapterApi?.format === "delimited";
  const episodePage = chapterApi?.episodePage;
  const usesEpisodeUrl = /(?<![A-Za-z0-9_])@episodeUrl(?![A-Za-z0-9_])/;
  const embedsUrl = episodePage && (usesEpisodeUrl.test(episodePage.url)
    || Object.values(episodePage.query ?? {}).some(value => typeof value === "string" && usesEpisodeUrl.test(value)));
  const { roadSeparator = "$$$", episodeSeparator = "#", fieldSeparator = "$" } = chapterApi ?? {};
  if (delimited && [roadSeparator, episodeSeparator, fieldSeparator].some(value => typeof value !== "string" || !value)) {
    throw new hg.PluginError("INVALID_ARGUMENT", "Kazumi 选集分隔符不能为空");
  }
  const blank = value => typeof value === "string" && !value.trim();
  const chapterPaths = !chapterApi ? {
    roads: xp("chapterRoads", "//"), episodes: xp("chapterResult"),
  } : delimited ? {
    roadNames: jp(chapterApi, "roadNamesPath"),
    roadEpisodes: jp(chapterApi, "roadEpisodesPath"),
  } : {
    roads: blank(chapterApi.roadsPath) ? [] : jp(chapterApi, "roadsPath", "$.data.roads[*]"),
    roadName: blank(chapterApi.roadsPath) || blank(chapterApi.roadNamePath)
      ? undefined : jp(chapterApi, "roadNamePath", "$.name"),
    episodes: jp(chapterApi, "episodesPath", "$.episodes[*]"),
    name: jp(chapterApi, "episodeNamePath", "$.name"),
    href: blank(chapterApi.episodeUrlPath) ? undefined : jp(chapterApi, "episodeUrlPath", "$.url"),
  };
  const captures = Object.entries(chapterApi?.variables ?? {}).map(([name, path]) => [name, compileJsonPath(hg, path, name)]);
  const playbackHeaders = {};
  if (text(rule.userAgent)) playbackHeaders["user-agent"] = text(rule.userAgent);
  if (text(rule.referer)) playbackHeaders.referer = text(rule.referer);
  const digest = (...parts) => hg.codec.hexEncode(hg.crypto.digest("sha256", JSON.stringify(parts)));
  const firstJson = (value, path) => path ? jsonPath(value, path)[0] : undefined;
  let recentResults;
  let cacheWrite = Promise.resolve();
  const DETAIL_MAX_BYTES = 4 * 1024 * 1024;
  const detailCache = new Map();
  let detailCacheBytes = 0;
  function detailSize(id, value) {
    const encoded = JSON.stringify(value, (_, v) => v && typeof v.href === "string" ? v.href : v);
    return (String(id).length + (encoded?.length ?? 0)) * 2;
  }
  function cachedDetail(id) {
    const hit = detailCache.get(id);
    if (!hit) return undefined;
    detailCache.delete(id);
    detailCache.set(id, hit);
    return hit.value;
  }
  function rememberDetail(id, value) {
    const existing = detailCache.get(id);
    if (existing) {
      detailCacheBytes -= existing.bytes;
      detailCache.delete(id);
    }
    const bytes = detailSize(id, value);
    if (bytes > DETAIL_MAX_BYTES) return;
    detailCache.set(id, { value, bytes });
    detailCacheBytes += bytes;
    while (detailCacheBytes > DETAIL_MAX_BYTES && detailCache.size) {
      const oldestKey = detailCache.keys().next().value;
      detailCacheBytes -= detailCache.get(oldestKey).bytes;
      detailCache.delete(oldestKey);
    }
  }

  async function recentRecords() {
    if (recentResults) return recentResults;
    const stored = await hg.storage.get("recent");
    return recentResults ??= new Map(stored ?? []);
  }

  async function storeRecords(key, value) {
    try {
      await hg.storage.set(key, value);
    } catch (error) {
      if (error?.code !== "STORAGE_FULL") throw error;
      hg.log.warn("Kazumi 作品缓存已满，当前搜索仍可继续使用");
    }
  }

  function rememberItems(records, size) {
    const write = cacheWrite.then(async () => {
      for (const entry of await recentRecords()) {
        const [id] = entry;
        if (records.has(id)) continue;
        const length = recordSize(entry);
        if (size + length > MAX_RECENT_BYTES) continue;
        records.set(...entry);
        size += length;
      }
      recentResults = records;
      await storeRecords("recent", [...records]);
    });
    cacheWrite = write.catch(() => {});
    return write;
  }

  async function request(url, options, ctx) {
    if (!url) throw new hg.PluginError("UPSTREAM_CHANGED", "Kazumi 请求地址无效");
    const response = await hg.http.fetch({
      ...options, url: url.href, signal: ctx.signal,
      headers: { referer: base.href, ...options.headers },
    });
    if (!response.ok) {
      throw new hg.PluginError("UPSTREAM_ERROR", "Kazumi 接口返回 HTTP " + response.status, { details: { status: response.status } });
    }
    return response;
  }

  function apiRequest(config, vars, ctx, extra = {}) {
    const url = httpUrl(template(hg, config.url.trim(), vars, true));
    const method = text(config.method ?? "GET").toUpperCase();
    if (method !== "GET" && method !== "POST") {
      throw new hg.PluginError("UNSUPPORTED", "Kazumi API 仅支持 GET 和 POST");
    }
    const fields = renderFields(hg, config.headers, vars);
    const headers = Object.fromEntries(Object.entries(fields).map(([name, value]) => [name.toLowerCase(), value]));
    let body;
    if (method === "POST" && config.body != null) {
      if (config.bodyType === "json") body = { json: render(hg, config.body, vars) };
      if (config.bodyType === "form") body = { form: renderFields(hg, config.body, vars) };
    }
    return request(url, { method, headers, body, query: renderFields(hg, config.query, vars), responseType: "json", ...extra }, ctx)
      .then(response => response.data);
  }

  function document(html) {
    return { handle: hg.html.parse(html).first("html") };
  }

  function* apiRows(nodes, paths) {
    const sourceTemplate = text(searchApi?.sourceTemplate);
    for (const node of nodes) {
      const source = scalar(firstJson(node, paths.source));
      yield {
        title: scalar(firstJson(node, paths.name)),
        source: sourceTemplate && source ? sourceTemplate.replaceAll("@source", encodeURIComponent(source)) : source,
        cover: text(firstJson(node, paths.cover)),
      };
    }
  }

  function* htmlRows(nodes, paths, coverAttribute = "src") {
    for (const node of nodes) {
      yield {
        title: text(xpath(node, paths.name, true)?.handle.text()),
        source: text(xpath(node, paths.source, true)?.handle.attr("href")),
        cover: paths.cover && text(xpath(node, paths.cover, true)?.handle.attr(coverAttribute)),
      };
    }
  }

  async function mediaItems(rows, { sourceBase = base.href, coverBase = sourceBase } = {}) {
    const items = [];
    const records = new Map();
    let size = 2;
    for (const { title: rawTitle, source: rawSource, cover: rawCover } of rows) {
      let source = rawSource;
      if (!chapterApi) {
        const address = episodeUrl(source, base, sourceBase);
        if (!address) continue;
        source = address.origin === base.origin ? address.href.slice(address.origin.length) : address.href;
      }
      if (!rawTitle || !source || source.length > MAX_URL_BYTES) continue;
      const id = digest(source);
      if (records.has(id)) continue;
      const title = displayText(rawTitle);
      const record = { title, source };
      size += recordSize([id, record]);
      if (size > MAX_RECENT_BYTES) break;
      records.set(id, record);
      const cover = httpUrl(rawCover, coverBase)?.href;
      items.push({ id, title, type: "anime", cover });
      if (items.length === MAX_PAGE_ITEMS) break;
    }
    if (records.size) await rememberItems(records, size);
    return items;
  }

  async function search({ query }, ctx) {
    if (searchApi) {
      const data = await apiRequest(searchApi.request, { keyword: query }, ctx);
      return { items: await mediaItems(apiRows(jsonPath(data, searchPaths.list), searchPaths)), next: null };
    }
    const url = httpUrl(rule.searchURL.replaceAll("@keyword", encodeURIComponent(query).replaceAll("%20", "+")));
    let options = {};
    if (rule.usePost && url) {
      options = { method: "POST", body: { form: Object.fromEntries(url.searchParams) } };
      url.search = "";
    }
    const { data } = await request(url, options, ctx);
    return { items: await mediaItems(htmlRows(xpath(document(data), searchPaths.list), searchPaths)), next: null };
  }

  async function listCatalog({ categoryId, cursor, limit = 40 }, ctx) {
    const category = catalogCategories.get(categoryId);
    if (!category) throw new hg.PluginError("INVALID_ARGUMENT", "Kazumi 目录分类不存在");

    if (catalogIsApi) {
      const offset = cursor === undefined ? 0 : Number(cursor);
      if (cursor !== undefined && (!catalogPaths.total || !Number.isSafeInteger(offset) || offset < 0 || String(offset) !== cursor)) {
        throw new hg.PluginError("INVALID_ARGUMENT", "Kazumi 目录分页游标无效");
      }
      if (!Number.isInteger(limit) || limit < 1 || limit > MAX_PAGE_ITEMS) {
        throw new hg.PluginError("INVALID_ARGUMENT", "Kazumi 目录每页条数必须为 1–100");
      }
      const url = httpUrl(template(hg, category.url.trim(), { offset, limit }, true), base.href);
      const response = await request(url, { responseType: "json" }, ctx);
      const nodes = jsonPath(response.data, catalogPaths.list);
      const total = catalogPaths.total ? Number(scalar(firstJson(response.data, catalogPaths.total)) || NaN) : undefined;
      if (catalogPaths.total && (!Number.isSafeInteger(total) || total < 0)) {
        throw new hg.PluginError("UPSTREAM_CHANGED", "Kazumi 目录响应缺少有效总数");
      }
      const end = offset + nodes.length;
      const next = nodes.length && end < total ? String(end) : null;
      const items = await mediaItems(apiRows(nodes, catalogPaths), { coverBase: response.url });
      return { items, next, total };
    }

    const start = httpUrl(category.url.trim(), base.href);
    const url = cursor === undefined ? start : httpUrl(cursor);
    if (!url || (cursor !== undefined && (!catalogPaths.next || url.origin !== start.origin))) {
      throw new hg.PluginError("INVALID_ARGUMENT", "Kazumi 目录分页地址无效");
    }
    const response = await request(url, {}, ctx);
    const page = document(response.data);
    const nodes = xpath(page, catalogPaths.list);
    const nextLink = catalogPaths.next && xpath(page, catalogPaths.next, true)?.handle.attr("href");
    const nextUrl = httpUrl(text(nextLink), response.url);
    if (nextUrl) nextUrl.hash = "";
    const next = nextUrl?.origin === start.origin && nextUrl.href !== url.href && nextUrl.href !== response.url
      ? nextUrl.href : null;
    const rows = htmlRows(nodes, catalogPaths, text(catalog.coverAttribute) || "src");
    return { items: await mediaItems(rows, { sourceBase: response.url }), next };
  }

  function apiRoads(response) {
    if (!delimited) {
      return jsonPath(response, chapterPaths.roads).map(node => ({
        label: scalar(firstJson(node, chapterPaths.roadName)),
        episodes: jsonPath(node, chapterPaths.episodes).map(episode => ({
          label: scalar(firstJson(episode, chapterPaths.name)),
          href: scalar(firstJson(episode, chapterPaths.href)),
        })),
      }));
    }
    const names = scalar(firstJson(response, chapterPaths.roadNames)).split(roadSeparator);
    const groups = scalar(firstJson(response, chapterPaths.roadEpisodes)).split(roadSeparator);
    return groups.map((group, index) => ({
      label: text(names[index]),
      episodes: group.split(episodeSeparator).map(entry => {
        const split = entry.indexOf(fieldSeparator);
        if (split < 0) return;
        return { label: text(entry.slice(0, split)), href: text(entry.slice(split + fieldSeparator.length)) };
      }),
    }));
  }

  function playbackTarget(href, vars, roadIndex, episodeIndex) {
    if (!episodePage) return { url: episodeUrl(href, base) };
    if (embedsUrl && !href) return {};
    const variables = { ...vars, episodeUrl: href, roadIndex, roadNumber: roadIndex + 1, episodeIndex, episodeNumber: episodeIndex + 1 };
    const url = episodeUrl(template(hg, episodePage.url, variables, true), base);
    if (!url) return {};
    for (const [key, value] of Object.entries(renderFields(hg, episodePage.query, variables))) {
      url.searchParams.set(key, value);
    }
    const direct = embedsUrl ? httpUrl(href) : undefined;
    return { url, direct: direct && mediaFormat(direct) ? direct : undefined };
  }

  async function detail(id, ctx, remember = false, fresh = false, bypassHttp = false) {
    if (!/^[0-9a-f]{64}$/.test(id)) throw new hg.PluginError("NOT_FOUND", "Kazumi 作品记录不存在");
    if (!fresh) {
      const hit = cachedDetail(id);
      if (hit) return hit;
    }
    const key = "media:" + id;
    const recent = (await recentRecords()).get(id);
    const saved = !recent || remember ? await hg.storage.get(key) : undefined;
    const record = recent ?? saved;
    if (!record) throw new hg.PluginError("NOT_FOUND", "Kazumi 作品记录不存在");
    if (remember && recent && recent.title !== saved?.title) {
      await storeRecords(key, record);
    }
    const vars = Object.assign(Object.create(null), { source: record.source });
    const cacheOption = bypassHttp ? { cache: { ttlSec: 0 } } : {};
    let roads;
    if (chapterApi) {
      const response = await apiRequest(chapterApi.request, vars, ctx, cacheOption);
      for (const [name, path] of captures) {
        const value = firstJson(response, path);
        if (value == null) throw new hg.PluginError("UPSTREAM_CHANGED", "Kazumi 选集响应缺少变量 " + name);
        vars[name] = value;
      }
      roads = apiRoads(response);
    } else {
      const address = httpUrl(record.source, base.href);
      const { data: html } = await request(address, { ...(address?.origin === base.origin ? {} : { credentials: "omit" }), ...cacheOption }, ctx);
      roads = xpath(document(html), chapterPaths.roads).map(node => ({
        episodes: xpath(node, chapterPaths.episodes).map(({ handle }) => ({
          label: text(handle.text()).replace(/\s+/g, ""), href: text(handle.attr("href")),
        })),
      }));
    }

    const playlists = [];
    const roadCounts = new Map();
    const roadLabels = new Map();
    for (const road of roads) {
      if (road.label) occurrence(roadLabels, road.label);
    }
    for (const [roadIndex, road] of roads.entries()) {
      const roadKey = roadLabels.get(road.label) > 1
        ? digest(road.label, road.episodes.flatMap(entry => entry?.href ? [entry.href] : []).sort())
        : road.label || roadIndex;
      const playlistId = digest(id, roadKey, occurrence(roadCounts, roadKey));
      const episodes = [];
      const episodeCounts = new Map();
      const labelCounts = new Map();
      for (const entry of road.episodes) {
        if (entry?.label) occurrence(labelCounts, entry.label);
      }
      for (const [episodeIndex, entry] of road.episodes.entries()) {
        if (!entry) continue;
        const { url, direct } = playbackTarget(entry.href, vars, roadIndex, episodeIndex);
        if (!url || url.href.length > MAX_URL_BYTES) continue;
        const key = labelCounts.get(entry.label) === 1 ? entry.label
          : JSON.stringify([entry.label, entry.href || episodeIndex]);
        const episodeNumber = Number(entry.label.match(/^(?:第\s*)?(\d+(?:\.\d+)?)(?:\s*集)?$/)?.[1]);
        episodes.push({
          id: digest(playlistId, key, occurrence(episodeCounts, key)),
          index: episodes.length + 1, label: entry.label ? displayText(entry.label) : "第" + (episodeIndex + 1) + "集",
          episodeNumber: Number.isFinite(episodeNumber) ? episodeNumber : undefined,
          url, direct,
        });
        if (episodes.length === MAX_EPISODES) break;
      }
      if (episodes.length) {
        playlists.push({ id: playlistId, label: road.label ? displayText(road.label) : "播放线路" + (playlists.length + 1), episodes });
        if (playlists.length === MAX_PLAYLISTS) break;
      }
    }
    if (!playlists.length) throw new hg.PluginError("UPSTREAM_CHANGED", "Kazumi 作品没有匹配到可用剧集");
    const result = { id, title: record.title, type: "anime", playlists };
    rememberDetail(id, result);
    return result;
  }

  function stream(url, headers) {
    const format = mediaFormat(url);
    return {
      url: url.href,
      ...(format ? { kind: "media", format } : { kind: "page" }),
      headers,
    };
  }

  return {
    ...(catalog && { catalog: {
      getCategories: () => catalog.categories.map(({ id, label }) => ({ id, label })),
      list: listCatalog,
    } }),
    search: { search },
    media: {
      async getDetail({ id }, ctx) {
        const result = await detail(id, ctx, true, true);
        return {
          ...result,
          playlists: result.playlists.map(({ episodes, ...road }) => ({
            ...road, episodes: episodes.map(({ url, direct, ...episode }) => episode),
          })),
        };
      },
      async resolvePlayback({ mediaId, playlistId, episodeId, reason }, ctx) {
        const result = await detail(mediaId, ctx, false, reason === "refresh", reason === "refresh");
        for (const playlist of result.playlists) {
          if (playlistId !== undefined && playlist.id !== playlistId) continue;
          const episode = playlist.episodes.find(item => item.id === episodeId);
          if (!episode) continue;
          const original = stream(episode.url, playbackHeaders);
          const streams = [original];
          if (episode.direct && episode.direct.href !== episode.url.href) {
            streams.unshift(stream(episode.direct, withPageReferer(episode.direct, episode.url, playbackHeaders)));
          } else if (original.kind === "page") {
            const staticMedia = await resolveKazumiPage(hg, episode.url, playbackHeaders, ctx);
            if (staticMedia) streams.unshift(staticMedia);
          }
          return { streams };
        }
        throw new hg.PluginError("NOT_FOUND", "Kazumi 片源已无此分集");
      },
    },
  };
}
