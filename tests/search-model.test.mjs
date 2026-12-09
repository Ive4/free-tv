import assert from "node:assert/strict";
import test from "node:test";
import { SearchIndex, searchHitKey } from "../src/plugins/searchModel.ts";

const hit = (pluginId, title, year, type, id = "one") => ({ pluginId, item: { id, title, year, type } });

test("appends compatible hits without changing the published group", () => {
  const index = new SearchIndex();
  const before = index.append([hit("a", "Ａ！")]);
  const compatible = hit("b", "A", 2026, "movie");
  const after = index.append([compatible, hit("c", "A", 2025, "movie"), hit("d", "A", 2026, "short"), compatible]);

  assert.deepEqual(after.map(group => group.hits.map(entry => entry.pluginId)), [["a", "b"], ["c"], ["d"]]);
  assert.equal(after[0].key, before[0].key);
  assert.equal(before.length, 1);
  assert.equal(before[0].hits.length, 1);

  const extended = index.append([hit("e", "A"), hit("b", "renamed", 2026, "movie")]);
  assert.deepEqual(extended.map(group => group.hits.map(entry => entry.pluginId)), [["a", "b", "e"], ["c"], ["d"]]);
  assert.equal(after[0].hits.length, 2);
  assert.strictEqual(extended[1], after[1]);
  assert.strictEqual(index.append([compatible]), extended);
});

test("keeps 60 pages of distinct titles in arrival order with unique hit keys", () => {
  const index = new SearchIndex();
  const expected = [];
  let distinctGroups;
  for (let source = 0; source < 60; source++) {
    const items = Array.from({ length: 40 }, (_, item) => {
      const pluginId = `p${source}`;
      const id = String(item);
      expected.push(JSON.stringify([pluginId, id]));
      return hit(pluginId, `Movie ${source} number ${item}`, 2026, "movie", id);
    });
    distinctGroups = index.append(items);
  }
  assert.equal(distinctGroups.length, 2400);
  assert.deepEqual(distinctGroups.map(group => group.key), expected);
  assert.deepEqual(distinctGroups.map(group => searchHitKey(group.hits[0])), expected);
  assert.notEqual(searchHitKey(hit("a:b", "A", undefined, undefined, "c")), searchHitKey(hit("a", "A", undefined, undefined, "b:c")));
});
