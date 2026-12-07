import assert from "node:assert/strict";
import { importTab, openPluginCenter } from "./frontend-navigation.mjs";

export async function testPluginCollection({ page, dispatch, base, distributionFiles, report }) {
  const root = "/distribution/collection";
  const missing = `${base}${root}/missing.json`;
  const put = (path, value) => distributionFiles.set(`${root}/${path}`, JSON.stringify(value));
  const source = (folder, name, entries) => {
    const plugins = entries.map(([id, label, version]) => {
      const url = `${id}.js`;
      const meta = { id, name: label, version, protocol: 1 };
      distributionFiles.set(`${root}/${folder}/${url}`, `export const meta = ${JSON.stringify(meta)};
export default () => ({media:{getDetail(){},resolvePlayback(){}}});`);
      return { ...meta, url };
    });
    put(`${folder}/manifest.json`, { name, plugins });
  };
  const current = ["fixture.shared", "原来源版本", "1.0.0"];
  const unique = ["fixture.unique", "独有插件", "1.0.0"];
  source("a", "来源甲", [current, unique]);
  source("b", "来源乙", [["fixture.shared", "其他来源版本", "2.0.0"]]);
  put("collection.json", {
    format: "freetv-collection",
    version: 1,
    name: "测试聚合",
    sources: [
      { type: "hpp", url: "a/manifest.json" },
      { type: "hpp", url: "b/manifest.json" },
      { type: "hpp", url: missing },
    ],
  });
  // Include an ordinary address in the batch to verify ungrouped rows stay visible.
  source("standalone", "独立列表", [["fixture.ordinary", "独立插件", "1.0.0"]]);

  await openPluginCenter(page);
  await importTab(page);
  const preview = page.getByRole("region", { name: "读取预览", exact: true });
  const address = page.getByRole("textbox", { name: "来源地址", exact: true });
  const read = page.getByRole("button", { name: "读取", exact: true });
  const firstGroup = preview.getByRole("group", { name: "来源甲", exact: true });
  const otherGroup = preview.getByRole("group", { name: "来源乙", exact: true });
  const currentItem = firstGroup.getByRole("checkbox", { name: "选择 原来源版本", exact: true });
  const otherItem = otherGroup.getByRole("checkbox", { name: "选择 其他来源版本", exact: true });
  const uniqueItem = firstGroup.getByRole("checkbox", { name: "选择 独有插件", exact: true });
  const all = preview.getByRole("checkbox", { name: "全选可导入条目", exact: true });
  const close = preview.getByRole("button", { name: "关闭预览", exact: true });

  await address.fill(`${base}${root}/collection.json\n${base}${root}/standalone/manifest.json`);
  await read.click();
  await preview.getByRole("checkbox", { name: "选择 独有插件", exact: true }).waitFor();
  assert.equal(await firstGroup.count(), 1, "Collection sources must be accessible by group name");
  await preview.getByRole("group", { name: missing, exact: true }).getByText(/HTTP 404/).waitFor();
  assert.equal(await preview.getByRole("checkbox", { name: "选择 独立插件", exact: true }).isChecked(), true);
  assert.equal(await uniqueItem.isChecked(), true);
  assert.equal(await currentItem.isChecked(), false);
  assert.equal(await otherItem.isChecked(), false);

  await close.click();
  await address.fill(`${base}${root}/collection.json`);
  await read.click();
  await currentItem.waitFor();
  await currentItem.check();
  await preview.getByRole("checkbox", { name: "仅安装，暂不启用", exact: true }).check();
  await preview.getByRole("button", { name: "导入所选（2）", exact: true }).click();
  await page.getByRole("region", { name: "插件导入结果" }).getByText("原来源版本 · 已安装，未启用", { exact: true }).waitFor();

  await read.click();
  await currentItem.waitFor();
  assert.equal(await currentItem.isChecked(), true);
  assert.equal(await otherItem.isChecked(), false);
  assert.equal(await all.isChecked(), true);
  await all.uncheck();
  await all.check();
  assert.equal(await currentItem.isChecked(), true);
  assert.equal(await otherItem.isChecked(), false);
  await preview.getByRole("button", { name: "保存订阅 · 测试聚合", exact: true }).click();
  const refresh = page.getByRole("button", { name: "刷新订阅 · 测试聚合", exact: true });
  await refresh.waitFor();
  const { value: state } = await dispatch({ action: "updates.state", params: {} });
  assert.deepEqual(state.subscriptions.map(({ kind }) => kind), ["collection"]);

  await close.click();
  await refresh.click();
  await otherItem.waitFor();
  assert.equal(await currentItem.isChecked(), false);
  assert.equal(await otherItem.isChecked(), false);
  assert.equal(await uniqueItem.isChecked(), false);
  await currentItem.check();
  await otherItem.check();
  assert.equal(await currentItem.isChecked(), false);
  assert.equal(await otherItem.isChecked(), true);

  source("a", "来源甲", [
    ["fixture.shared", "原来源版本", "1.1.0"],
    unique,
    ["fixture.added", "新增插件", "1.0.0"],
  ]);
  await close.click();
  await refresh.click();
  const addedItem = firstGroup.getByRole("checkbox", { name: "选择 新增插件", exact: true });
  await addedItem.waitFor();
  assert.equal(await addedItem.isChecked(), true);
  assert.equal(await currentItem.isChecked(), true);
  assert.equal(await otherItem.isChecked(), false);
  assert.equal(await uniqueItem.isChecked(), false);
  report.passed.push("Collection groups and isolated source failure, mixed batch, exclusive candidate selection, single subscription, and added or upgraded defaults on refresh");
}
