export async function openSettings(page) {
  await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "设置", exact: true }).click();
}
export async function openPluginCenter(page) {
  await openSettings(page);
  await page.getByRole("button", { name: "插件中心", exact: true }).click();
}

export async function selectCategorySource(page, name) {
  await page.getByRole("navigation", { name: "主导航" }).getByRole("button", { name: "分类", exact: true }).click();
  await page.locator(".category-source-current").click();
  const overview = page.getByRole("dialog", { name: "全部片源", exact: true });
  const find = overview.getByRole("button", { name: "搜索片源", exact: true });
  if (await find.getAttribute("aria-expanded") !== "true") await find.click();
  await overview.getByRole("searchbox", { name: "搜索片源名称", exact: true }).fill(name);
  await overview.getByRole("button", { name, exact: true }).click();
}
export const installedTab = page => page.getByRole("navigation", { name: "插件中心分栏" }).getByRole("button", { name: /^已安装/ }).click();
export async function importTab(page, kind) {
  await page.getByRole("navigation", { name: "插件中心分栏" }).getByRole("button", { name: /^导入与(列表)?订阅$/ }).click();
  if (kind) await page.getByRole("combobox", { name: "来源类型", exact: true }).selectOption({ label: kind });
}

export async function pasteSource(page, source) {
  const input = page.getByRole("textbox", { name: "来源内容", exact: true });
  if (!await input.isVisible()) await page.locator("summary").filter({ hasText: "粘贴内容" }).click();
  await input.fill(source);
  await page.locator(".plugin-local-import details").getByRole("button", { name: "读取", exact: true }).click();
  await page.getByRole("button", { name: "导入所选（1）", exact: true }).click();
  await page.getByRole("region", { name: "插件导入结果" }).waitFor();
}

export async function playerPanel(page, panel) {
  const detail = page.getByRole('dialog', {name:'作品详情',exact:true});
  if (await detail.isVisible() && ['详情','选集'].includes(panel)) return;
  if (await detail.isVisible()) await detail.getByRole('button',{name:'关闭详情',exact:true}).click();
  const label = {'播放设置':'画质与线路','详情':'作品详情'}[panel] || panel;
  const heading = page.locator('.legacy-panel-heading:visible');
  if (await heading.getByRole('heading',{name:label,exact:true}).isVisible()) return;
  if (await heading.isVisible()) await heading.getByRole('button',{name:'关闭面板'}).click();
  const player = page.locator('.hg-player-ui:visible');
  await player.hover();
  if (panel === '选集') {
    await player.getByRole('button',{name:'选集',exact:true}).click();
  } else {
    await player.getByRole('button',{name:'更多',exact:true}).click();
    await player.locator('.hg-more-menu').getByRole('button',{name:label,exact:true}).click();
  }
}
export async function chooseEpisode(page, name) {
  await playerPanel(page, '选集');
  await page.getByRole('button', {name, exact: true}).click();
  await playerPanel(page, '播放设置');
}
