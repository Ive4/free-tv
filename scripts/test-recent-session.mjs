import assert from 'node:assert/strict';
import { build } from 'esbuild';

const bundle = await build({
  entryPoints: ['src/plugins/recentSession.ts'],
  bundle: true,
  write: false,
  format: 'esm',
  platform: 'node',
  plugins: [{
    name: 'client-stub',
    setup(build) {
      build.onResolve({ filter: /\/client$|\.\.?\/client$/ }, () => ({ path: 'client-stub', namespace: 'stub' }));
      build.onLoad({ filter: /.*/, namespace: 'stub' }, () => ({
        contents: `
          export const onPluginAuthFailure = () => () => {};
          export const onPluginAuthSuccess = () => () => {};
          export const pluginCommand = async () => null;
          export const releaseMedia = () => {};
        `,
      }));
    },
  }],
});

let nextTimerId = 1;
const timers = new Map();
const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;
globalThis.setTimeout = (fn, delay) => {
  const id = nextTimerId++;
  timers.set(id, { fn, delay });
  return id;
};
globalThis.clearTimeout = id => {
  timers.delete(id);
};

const { RecentSessions, recentSessionKey, isParkable } = await import(
  `data:text/javascript;base64,${Buffer.from(bundle.outputFiles[0].text).toString('base64')}`
);

const deferred = () => {
  let resolve, reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
};

const makeMedia = (sessionId, { version = 1, local = false, sourceKind = 'hls', resolverKind, expiresAt } = {}) => ({
  sessionId,
  version,
  url: `http://127.0.0.1/hpp/${sessionId}/0?v=${version}`,
  format: sourceKind === 'hls' ? 'hls' : 'progressive',
  playback: { local, ...(expiresAt !== undefined ? { expiresAt } : {}) },
  choices: {
    source: { streams: [{ index: 0, kind: sourceKind }], streamIndex: 0 },
    ...(resolverKind ? { resolver: { pluginId: 'resolver', streams: [{ index: 0, kind: resolverKind }], streamIndex: 0 } } : {}),
  },
});

const selection = { streamIndex: 0, resolverStreamIndex: 0, resolverServers: {} };

// 1. park calls deactivate & has() is true; take calls activate once and second take returns undefined.
let now = 10_000;
const events = [];
const transport = {
  activate: async (sessionId, version) => { events.push(['activate', sessionId, version]); },
  deactivate: (sessionId, version) => { events.push(['deactivate', sessionId, version]); },
  release: sessionId => { events.push(['release', sessionId]); },
};
const parked = new RecentSessions(transport, () => now);
const keyA = recentSessionKey('env', 'plugin.a', 'media-1', 'pl-1', 'ep-1', 'srv-1');
assert.equal(parked.park(keyA, makeMedia('sess-a', { version: 2 }), selection), true);
assert.equal(parked.has(keyA), true);
assert.deepEqual(events, [['deactivate', 'sess-a', 2]]);
assert.equal(timers.size, 1);

const takenA = await parked.take(keyA);
assert.equal(takenA?.media.sessionId, 'sess-a');
assert.deepEqual(takenA?.selection, selection);
assert.equal(timers.size, 0);
assert.equal(parked.has(keyA), false);
assert.equal(await parked.take(keyA), undefined);
assert.deepEqual(events, [['deactivate', 'sess-a', 2], ['activate', 'sess-a', 2]]);

// 2. Expiry timer releases session, and has()/take() reject sessions within MIN_REMAINING_MS (5s).
events.length = 0;
assert.equal(parked.park(keyA, makeMedia('sess-ttl', { expiresAt: now + 20_000 }), selection), true);
assert.equal(timers.size, 1);
const [[ttlTimerId, ttlTimer]] = [...timers.entries()];
assert.equal(ttlTimer.delay, 15_000);
ttlTimer.fn();
timers.delete(ttlTimerId);
assert.equal(parked.has(keyA), false);
assert.deepEqual(events, [['deactivate', 'sess-ttl', 1], ['release', 'sess-ttl']]);

events.length = 0;
assert.equal(parked.park(keyA, makeMedia('sess-exp-has', { expiresAt: now + 20_000 }), selection), true);
now += 11_000; // entry.expires = original_now + 15_000, now + 5_000 = original_now + 16_000 >= entry.expires
assert.equal(parked.has(keyA), false);
assert.ok(events.some(([kind, id]) => kind === 'release' && id === 'sess-exp-has'));

events.length = 0;
assert.equal(parked.park(keyA, makeMedia('sess-exp-take'), selection), true);
now += 86_000; // within 5s of 90s PARK_TTL_MS
assert.equal(await parked.take(keyA), undefined);
assert.ok(events.some(([kind, id]) => kind === 'release' && id === 'sess-exp-take'));

// 3. LRU eviction past MAX_PARKED = 2 releases oldest entry.
events.length = 0;
const key1 = recentSessionKey('env', 'p', 'm1', 'pl', 'e1', undefined);
const key2 = recentSessionKey('env', 'p', 'm2', 'pl', 'e2', undefined);
const key3 = recentSessionKey('env', 'p', 'm3', 'pl', 'e3', undefined);
assert.equal(parked.park(key1, makeMedia('s1'), selection), true);
assert.equal(parked.park(key2, makeMedia('s2'), selection), true);
assert.equal(parked.park(key3, makeMedia('s3'), selection), true);
assert.equal(parked.has(key1), false);
assert.equal(parked.has(key2), true);
assert.equal(parked.has(key3), true);
assert.ok(events.some(([kind, id]) => kind === 'release' && id === 's1'));
parked.clear();
assert.ok(events.some(([kind, id]) => kind === 'release' && id === 's2'));
assert.ok(events.some(([kind, id]) => kind === 'release' && id === 's3'));
assert.equal(timers.size, 0);

// 4. isParkable & park reject local, torrent, external, null, and expiring (<=10s) sessions.
assert.equal(isParkable(null, now), false);
assert.equal(isParkable(makeMedia('s-loc', { local: true }), now), false);
assert.equal(isParkable(makeMedia('s-tor', { sourceKind: 'torrent' }), now), false);
assert.equal(isParkable(makeMedia('s-ext', { sourceKind: 'external' }), now), false);
assert.equal(isParkable(makeMedia('s-res-tor', { resolverKind: 'torrent' }), now), false);
assert.equal(isParkable(makeMedia('s-res-ext', { resolverKind: 'external' }), now), false);
assert.equal(isParkable(makeMedia('s-soon', { expiresAt: now + 10_000 }), now), false);
assert.equal(isParkable(makeMedia('s-ok', { expiresAt: now + 10_001 }), now), true);

events.length = 0;
assert.equal(parked.park(key1, makeMedia('s-unparkable', { sourceKind: 'torrent' }), selection), false);
assert.deepEqual(events, [['release', 's-unparkable']]);

// 5. clear() during an in-flight take() activation releases the session and returns undefined.
const gate = deferred();
const releasedRace = [];
const raceParked = new RecentSessions({
  activate: () => gate.promise,
  deactivate() {},
  release: id => releasedRace.push(id),
}, () => now);
assert.equal(raceParked.park(key1, makeMedia('s-race'), selection), true);
const taking = raceParked.take(key1);
await Promise.resolve();
raceParked.clear();
assert.equal(raceParked.park(key2, makeMedia('s-other'), selection), true);
raceParked.clear();
gate.resolve();
assert.equal(await taking, undefined);
assert.deepEqual(releasedRace, ['s-other', 's-race']);

console.log('Recent session: park/take lifecycle, TTL expiry, LRU eviction, filter guards, and clear() race passed.');
