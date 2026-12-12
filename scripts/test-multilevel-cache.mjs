import assert from 'node:assert/strict';
import { build } from 'esbuild';

const reactStub = `
  export const useCallback = fn => fn;
  export const useRef = value => ({ current: value });
  export const useEffect = (effect) => {
    const cleanup = effect();
    if (cleanup) globalThis.__cleanups.push(cleanup);
  };
`;

const clientStub = `
  export const cancelTorrentSelection = () => {};
  export const releaseMedia = () => {};
  export const pluginCommand = (...args) => globalThis.__mockPluginCommand(...args);
`;

const bundle = await build({
  entryPoints: ['src/plugins/usePluginRequests.ts', 'src/plugins/metadataCache.ts'],
  outdir: 'out',
  bundle: true,
  write: false,
  splitting: false,
  format: 'esm',
  platform: 'node',
  plugins: [{
    name: 'multilevel-cache-stubs',
    setup(build) {
      build.onResolve({ filter: /^react$|\/client$|\.\.?\/client$/ }, args => ({ path: args.path, namespace: 'stub' }));
      build.onLoad({ filter: /.*/, namespace: 'stub' }, ({ path }) => ({
        contents: path === 'react' ? reactStub : clientStub,
      }));
    },
  }],
});

const requestsUrl = `data:text/javascript;base64,${Buffer.from(bundle.outputFiles[0].text).toString('base64')}`;
const cacheUrl = `data:text/javascript;base64,${Buffer.from(bundle.outputFiles[1].text).toString('base64')}`;

// Evaluate both modules with shared single module instances: re-bundle a tiny barrel exposing both.
const barrelBundle = await build({
  stdin: {
    contents: `
      export * from './src/plugins/usePluginRequests.ts';
      export * from './src/plugins/metadataCache.ts';
    `,
    resolveDir: process.cwd(),
    loader: 'ts',
  },
  bundle: true,
  write: false,
  format: 'esm',
  platform: 'node',
  plugins: [{
    name: 'multilevel-cache-stubs',
    setup(build) {
      build.onResolve({ filter: /^react$|\/client$|\.\.?\/client$/ }, args => ({ path: args.path, namespace: 'stub' }));
      build.onLoad({ filter: /.*/, namespace: 'stub' }, ({ path }) => ({
        contents: path === 'react' ? reactStub : clientStub,
      }));
    },
  }],
});
void requestsUrl;
void cacheUrl;

globalThis.__cleanups = [];
let ipcLog = [];
let snapshotHandler = async () => null;
let callHandler = async () => { throw new Error('unexpected live call'); };
globalThis.__mockPluginCommand = async (action, params) => {
  ipcLog.push({ action, params });
  if (action === 'content.snapshot') return snapshotHandler(params);
  if (action === 'call') return callHandler(params);
  return null;
};

const { usePluginRequests, clearMetadataCache, peekMetadata, storeMetadata } = await import(
  `data:text/javascript;base64,${Buffer.from(barrelBundle.outputFiles[0].text).toString('base64')}`
);

const plugin = {
  meta: { id: 'fixture.multi', name: 'MultiCache', version: '1.0.0' },
  revision: 'rev-1',
  endpoint: { id: 'default', url: 'https://example.com' },
  enabled: true,
  status: 'ready',
  methods: ['media.getDetail', 'search.search', 'search.suggest', 'catalog.getCategories'],
};

const req = usePluginRequests();

// 1. L1 RAM hit returns immediately with 0 IPC calls.
ipcLog = [];
storeMetadata(plugin, 'media.getDetail', { id: 'v1' }, { id: 'v1', title: 'L1 Detail', playlists: [] });
const l1Events = [];
const d1 = await req.read(plugin, 'media.getDetail', { id: 'v1' }, false, (v, meta) => l1Events.push([v.title, meta]));
assert.equal(d1.title, 'L1 Detail');
assert.deepEqual(l1Events, [['L1 Detail', { fresh: true, source: 'memory' }]]);
assert.equal(ipcLog.length, 0);

// 2. L1 miss -> L2 disk fresh:true promotes to L1 and skips upstream `call`.
clearMetadataCache(false);
ipcLog = [];
snapshotHandler = async params => {
  assert.equal(params.withMeta, true);
  assert.equal(params.method, 'media.getDetail');
  return { value: { id: 'v1', title: 'L2 Fresh', playlists: [] }, fresh: true };
};
const l2FreshEvents = [];
const d2 = await req.read(plugin, 'media.getDetail', { id: 'v1' }, false, (v, meta) => l2FreshEvents.push([v.title, meta]));
assert.equal(d2.title, 'L2 Fresh');
assert.deepEqual(l2FreshEvents, [['L2 Fresh', { fresh: true, source: 'disk' }]]);
assert.equal(ipcLog.length, 1);
assert.equal(ipcLog[0].action, 'content.snapshot');
// Promoted to L1 -> next read costs 0 IPC calls.
ipcLog = [];
const d2Promoted = await req.read(plugin, 'media.getDetail', { id: 'v1' });
assert.equal(d2Promoted.title, 'L2 Fresh');
assert.equal(ipcLog.length, 0);

// 3. L1 miss -> L2 disk fresh:false surfaces stale preview immediately and refreshes in background.
clearMetadataCache(false);
ipcLog = [];
const searchEvents = [];
let resolveLive;
const liveGate = new Promise(r => { resolveLive = r; });
snapshotHandler = async params => {
  assert.equal(params.withMeta, true);
  return { value: { items: [{ id: 's1', title: 'Stale Search' }], next: null }, fresh: false };
};
callHandler = async params => {
  assert.equal(params.saveSnapshot, true);
  assert.equal(params.refreshHttp, undefined);
  await liveGate;
  return { items: [{ id: 's1', title: 'Fresh Search' }], next: null };
};
const searchPromise = req.readSearch(plugin, 'search.search', { query: 'test', filters: {}, limit: 40 }, {
  onCache: (v, meta) => searchEvents.push([v.items[0].title, meta]),
});
// Wait a few microtask turns for content.snapshot -> onCache to run before live `call` resolves.
for (let i = 0; i < 6; i++) await Promise.resolve();
assert.deepEqual(searchEvents, [['Stale Search', { fresh: false, source: 'disk' }]]);
resolveLive();
const searchResult = await searchPromise;
assert.equal(searchResult.items[0].title, 'Fresh Search');
assert.deepEqual(ipcLog.map(i => i.action), ['content.snapshot', 'call']);
assert.equal(peekMetadata(plugin, 'search.search', { query: 'test', filters: {}, limit: 40 })?.items[0].title, 'Fresh Search');

// 4. refresh:true bypasses L1 & L2 and passes refreshHttp:true.
ipcLog = [];
callHandler = async params => {
  assert.equal(params.refreshHttp, true);
  assert.equal(params.saveSnapshot, true);
  return { id: 'v1', title: 'Forced Live', playlists: [] };
};
const forced = await req.read(plugin, 'media.getDetail', { id: 'v1' }, true);
assert.equal(forced.title, 'Forced Live');
assert.deepEqual(ipcLog.map(i => i.action), ['call']);
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'v1' })?.title, 'Forced Live');

// 5. search.suggest never reads content.snapshot or sets saveSnapshot.
clearMetadataCache(false);
ipcLog = [];
callHandler = async params => {
  assert.equal(params.saveSnapshot, undefined);
  return ['hint-1', 'hint-2'];
};
const hints1 = await req.readSearch(plugin, 'search.suggest', { query: 'abc' });
assert.deepEqual(hints1, ['hint-1', 'hint-2']);
assert.deepEqual(ipcLog.map(i => i.action), ['call']);
ipcLog = [];
const hints2 = await req.readSearch(plugin, 'search.suggest', { query: 'abc' });
assert.deepEqual(hints2, ['hint-1', 'hint-2']);
assert.equal(ipcLog.length, 0);

// 6. >256 entries stay cached and survive +24h clock jump without TTL expiry.
clearMetadataCache(false);
for (let i = 0; i < 300; i++) {
  storeMetadata(plugin, 'media.getDetail', { id: `bulk-${i}` }, { id: `bulk-${i}`, title: `Item ${i}`, playlists: [] });
}
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'bulk-0' })?.title, 'Item 0');
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'bulk-299' })?.title, 'Item 299');

const realDateNow = Date.now;
try {
  Date.now = () => realDateNow() + 24 * 60 * 60 * 1000;
  ipcLog = [];
  const after24h = await req.read(plugin, 'media.getDetail', { id: 'bulk-0' });
  assert.equal(after24h.title, 'Item 0');
  assert.equal(ipcLog.length, 0);
} finally {
  Date.now = realDateNow;
}

// 7. >32 MiB byte budget evicts least recently used entry while preserving recently touched & newest entries.
clearMetadataCache(false);
const chunkStr = 'x'.repeat(6 * 1024 * 1024); // ~12 MiB UTF-16 in cache estimator
storeMetadata(plugin, 'media.getDetail', { id: 'big-1' }, { id: 'big-1', title: chunkStr, playlists: [] });
storeMetadata(plugin, 'media.getDetail', { id: 'big-2' }, { id: 'big-2', title: chunkStr, playlists: [] });
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'big-1' })?.id, 'big-1'); // big-1 is now MRU, big-2 is LRU
storeMetadata(plugin, 'media.getDetail', { id: 'big-3' }, { id: 'big-3', title: chunkStr, playlists: [] });
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'big-2' }), undefined);
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'big-1' })?.id, 'big-1');
assert.equal(peekMetadata(plugin, 'media.getDetail', { id: 'big-3' })?.id, 'big-3');

for (const fn of globalThis.__cleanups) fn();
console.log('Multi-level cache: L1 RAM (>256 & 24h), 32 MiB LRU eviction, L2 fresh promotion, L2 stale SWR, forced refresh, and suggest L1-only passed.');
