export default function (hg) {
  const groups = [...new Map(channels.map(({ groupId, groupName }) =>
    [groupId, { id: groupId, label: groupName }])).values()];
  return { live: {
    getGroups() { return groups; },
    listChannels({ groupId, cursor, limit = 50 }) {
      const items = channels.filter(channel => !groupId || channel.groupId === groupId);
      const offset = cursor === undefined ? 0 : Number(cursor);
      if (!Number.isSafeInteger(offset) || offset < 0) {
        throw new hg.PluginError("INVALID_ARGUMENT", "无效的频道分页位置");
      }
      const end = offset + limit;
      return {
        items: items.slice(offset, end).map(({ id, groupId, name, logo }) => ({ id, groupId, name, logo })),
        next: end < items.length ? String(end) : null,
      };
    },
    resolve({ channelId }) {
      const channel = channels.find(item => item.id === channelId);
      if (!channel) throw new hg.PluginError("NOT_FOUND", "频道已从直播列表移除");
      return { streams: [{ url: channel.url, format: channel.format, live: true }] };
    },
  } };
}
