const text = (value) => typeof value === "string" ? value.trim() : "";
const identifier = (value) => Number.isSafeInteger(value) ? String(value) : text(value);

function resourceUrl(value, base) {
  const input = text(value);
  if (!input || /[\x00-\x1f\x7f]/.test(input)) return;
  try {
    const url = new URL(input, base);
    if ((url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password && url.href.length <= 8192) {
      return url;
    }
  } catch {
    return;
  }
}

function cardTags(video) {
  const seen = new Set();
  const tags = [];
  const push = raw => {
    const label = text(raw);
    if (!label || seen.has(label)) return;
    seen.add(label);
    tags.push(label);
  };
  push(video.type_name);
  const vodClass = text(video.vod_class);
  if (vodClass) {
    for (const part of vodClass.split(/[,，/、|\s]+/)) push(part);
  }
  return tags.length ? tags.slice(0, 20) : undefined;
}

function card(video, base) {
  if (!video || typeof video !== "object") return;
  const id = identifier(video.vod_id);
  const title = text(video.vod_name);
  if (!id || !title) return;
  const year = Number(video.vod_year);
  const tags = cardTags(video);
  return {
    id, title,
    cover: resourceUrl(video.vod_pic, base)?.href,
    year: Number.isSafeInteger(year) && year > 0 ? year : undefined,
    badge: text(video.vod_remarks) || undefined,
    ...(tags ? { tags } : {}),
  };
}

function nextOccurrence(counts, key) {
  const count = counts.get(key) ?? 0;
  counts.set(key, count + 1);
  return count;
}

export default function (hg, decodeXml, bridge) {
  const action = site.xml ? "videolist" : "detail";
  const digest = (...parts) => hg.codec.hexEncode(hg.crypto.digest("sha256", JSON.stringify(parts)));
  const spider = site.spider && createSpider(hg, bridge);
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

  async function request(query, ctx, bypassCache = false) {
    const url = new URL(site.api);
    for (const [key, value] of Object.entries(query)) url.searchParams.set(key, String(value));
    const response = await hg.http.fetch({
      url: url.href, responseType: site.xml ? "text" : "json", signal: ctx.signal,
      ...(bypassCache ? { cache: { ttlSec: 0 } } : {}),
    });
    if (!response.ok) throw new hg.PluginError("UPSTREAM_ERROR", `TVBox 接口返回 HTTP ${response.status}`, { details: { status: response.status } });
    let data = response.data;
    if (site.xml) {
      try {
        data = JSON.parse(decodeXml(data));
      } catch (error) {
        throw new hg.PluginError("UPSTREAM_CHANGED", "无法读取 TVBox XML 点播数据", { details: error.message });
      }
    }
    if (!data || (!Array.isArray(data.list) && !Array.isArray(data.class))) {
      throw new hg.PluginError("UPSTREAM_CHANGED", "TVBox 接口缺少作品或分类列表");
    }
    return { data, base: response.url };
  }

  function pageNumber(cursor) {
    const page = cursor === undefined ? 1 : Number(cursor);
    if (!Number.isSafeInteger(page) || page < 1) throw new hg.PluginError("INVALID_ARGUMENT", "TVBox 页码无效");
    return page;
  }

  function list({ data, base }, page) {
    if (!Array.isArray(data.list)) throw new hg.PluginError("UPSTREAM_CHANGED", "TVBox 接口缺少作品列表");
    const pageCount = Number(data.pagecount);
    const total = typeof data.total === "number" || text(data.total) ? Number(data.total) : NaN;
    return {
      items: data.list.map(video => card(video, base)).filter(Boolean),
      next: Number.isSafeInteger(pageCount) && page < pageCount ? String(page + 1) : null,
      total: Number.isSafeInteger(total) && total >= 0 ? total : undefined,
    };
  }

  function playlists(video, base) {
    const flags = text(video.vod_play_from).split("$$$");
    const lines = site.xml ? video.lines.entries : text(video.vod_play_url).split("$$$").map((episodes, index) => ({ flag: flags[index], episodes }));
    const lineCounts = new Map();
    const playlists = lines.flatMap(({ flag, episodes }) => {
      const label = text(flag);
      const id = digest(label, nextOccurrence(lineCounts, label));
      const episodeCounts = new Map();
      const parsed = [];
      for (const entry of episodes.split("#")) {
        const split = entry.indexOf("$");
        const raw = split < 0 ? entry : entry.slice(split + 1);
        const target = spider ? text(raw) : resourceUrl(raw, base);
        if (!target) continue;
        const index = parsed.length + 1;
        const label = split < 0 ? "" : text(entry.slice(0, split));
        const number = Number(label.match(/^(?:第\s*)?(\d+(?:\.\d+)?)(?:\s*集)?$/)?.[1]);
        const key = label || index;
        parsed.push({
          id: digest(id, key, nextOccurrence(episodeCounts, key)), index, target,
          label: label || undefined,
          episodeNumber: Number.isFinite(number) ? number : undefined,
        });
      }
      return parsed.length ? [{ id, label: label || undefined, episodes: parsed }] : [];
    });
    if (spider || site.needsResolver) return playlists;
    const priority = ({ episodes }) => mediaFormat(episodes[0].target) ? 0 : 1;
    return playlists.sort((a, b) => priority(a) - priority(b));
  }

  async function detail(id, ctx, fresh = false, bypassHttp = false) {
    if (!spider && !fresh) {
      const hit = cachedDetail(id);
      if (hit) return hit;
    }
    const { data, base } = await (spider ? spider.detail(id) : request({ ac: action, ids: id }, ctx, bypassHttp));
    if (!Array.isArray(data.list)) throw new hg.PluginError("UPSTREAM_CHANGED", "TVBox 接口缺少作品详情");
    const video = data.list.find(item => identifier(item?.vod_id) === id) ?? (spider && data.list.length === 1 ? data.list[0] : undefined);
    if (!video) throw new hg.PluginError("NOT_FOUND", "TVBox 片源已无此作品");
    const media = card({ ...video, vod_id: id }, base);
    if (!media) throw new hg.PluginError("UPSTREAM_CHANGED", "TVBox 作品详情缺少标题");
    const lines = playlists(video, base);
    if (!lines.length) throw new hg.PluginError("CONTENT_LOCKED", "该作品没有可用的 TVBox 播放地址");
    const result = { ...media, description: text(video.vod_content) || undefined, playlists: lines };
    if (!spider) rememberDetail(id, result);
    return result;
  }

  async function latest({ cursor }, ctx) {
    const page = pageNumber(cursor);
    return list(await (spider ? spider.recommendations() : request({ ac: action, pg: page }, ctx)), page);
  }
  return {
    home: {
      async getSections(_, ctx) {
        const { items, next } = await latest({}, ctx);
        return { items: items.length ? [{ id: "latest", title: spider ? "推荐" : "最近更新", layout: "row", items, more: !spider && next !== null }] : [] };
      },
      listSection: latest,
    },
    catalog: {
      async getCategories(_, ctx) {
        const { data } = await (spider ? spider.home() : request({}, ctx));
        const categories = Array.isArray(data.class) ? data.class : [];
        return categories.flatMap(entry => {
          const id = identifier(entry?.type_id);
          const label = text(entry?.type_name);
          return id && label ? [{ id, label }] : [];
        });
      },
      async list({ categoryId, cursor }, ctx) {
        const page = pageNumber(cursor);
        return list(await (spider ? spider.category(categoryId, String(page)) : request({ ac: action, t: categoryId, pg: page }, ctx)), page);
      },
    },
    ...(site.searchable ? { search: {
      async search({ query, cursor }, ctx) {
        const page = pageNumber(cursor);
        const params = site.xml ? { wd: query, pg: page } : { ac: action, wd: query, pg: page };
        return list(await (spider ? spider.search(query, String(page)) : request(params, ctx)), page);
      },
    } } : {}),
    media: {
      async getDetail({ id }, ctx) {
        const result = await detail(id, ctx, true);
        return {
          ...result,
          playlists: result.playlists.map(({ episodes, ...line }) => ({
            ...line, episodes: episodes.map(({ target, ...episode }) => episode),
          })),
        };
      },
      async resolvePlayback({ mediaId, playlistId, episodeId, reason }, ctx) {
        const result = await detail(mediaId, ctx, reason === "refresh", reason === "refresh");
        const lines = playlistId === undefined ? result.playlists : result.playlists.filter(line => line.id === playlistId);
        for (const line of lines) {
          const episode = line.episodes.find(item => item.id === episodeId);
          if (!episode) continue;
          if (spider) return spider.play(line.label ?? "", episode.target);
          const url = episode.target.href;
          const format = !site.needsResolver && mediaFormat(episode.target);
          return { streams: [format ? { url, format } : { url, kind: "page" }] };
        }
        throw new hg.PluginError("NOT_FOUND", "TVBox 片源已无此分集");
      },
    },
  };
}

function mediaFormat(url) {
  if (/\.m3u8$/i.test(url.pathname)) return "hls";
  if (/\.(?:mp4|m4v|mov|webm|ogv|mkv)$/i.test(url.pathname)) return "progressive";
}
