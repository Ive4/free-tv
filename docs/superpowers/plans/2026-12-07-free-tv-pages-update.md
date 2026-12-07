# FreeTV 开发者文档站更新 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将已确认的 FreeTV 公开文档同步到 https://ive4.github.io/free-tv/，并核对页面和下载内容与目标提交一致。

**Architecture:** GitHub Actions 在目标源码提交上构建并检查静态文档，由 Developer documentation 工作流发布到 Pages。以工作流的实际提交、Deploy 结果和线上内容作为验收依据。

**Tech Stack:** GitHub Actions、GitHub Pages、pnpm 10、Node.js 22、PowerShell。

**Spec:** [本地构建与 Pages 部署](../../developers/deployment.md) · [AGENTS.md](../../../AGENTS.md)

## Global Constraints

- 源码仓库为 `Ive4/free-tv`，发布分支为 `main`，站点基础路径为 `/free-tv/`。
- `.github/workflows/docs.yml` 通过 `workflow_dispatch` 手动运行，使用 `pnpm docs:build` 和 `pnpm docs:test` 检查产物。
- 公开文档和下载包由 `scripts/build-docs.mjs` 从白名单内的公开源文件生成。发布沿用文档工作流。
- 本计划的更新范围是已确认的公开文档。目标以明确的 Git 提交为准。

## Review Focus

- 工作区包含未提交的协议修改时，构建和线上包核对都要使用选定的提交。任务 1 第 1、3 步和任务 2 第 4 步覆盖。
- `main` 在构建和触发之间前进时，重新确认远端提交，运行结果必须对应新的明确目标。任务 2 第 1、3 步覆盖。
- 同一提交已有运行但状态为失败或进行中时，分别读取失败步骤或等候该运行。发布验收以实际成功的 Deploy 为准。任务 2 第 2、3 步覆盖。
- 首页能打开但子页面或资源链接使用了错误基础路径时，`build.json.base` 与受影响页面的在线检查应发现问题。任务 2 第 4 步覆盖。
- ZIP 可下载但内部仍是上一版协议时，按目标提交逐个比较受影响的包内文件。任务 2 第 4 步覆盖。

---

## 当前基线

2026-12-07 已核对 GitHub `main` 为 `5769134f6ff94c85df6f36b6cf76dfde0b47abc1`。该 SHA 的文档工作流和 Deploy 步骤成功。线上首页、HPP 协议总览与实现进度均显示 HGHub 协议出处更新，线上技能包内的两个修改文件与该 SHA 一致。当前版本可以直接复用这次发布结果。 [线上开发者站](https://ive4.github.io/free-tv/) · [部署记录](https://github.com/Ive4/free-tv/actions/runs/47811143827)

## 文件职责

| 路径 | 职责 |
| --- | --- |
| `docs/developers/`、`docs/plugin-protocol/` | 本次发布的公开文档源文件。 |
| `scripts/build-docs.mjs`、`scripts/test-docs.mjs` | 生成 HTML、下载文件及技能包，检查链接和包内容。 |
| `.github/workflows/docs.yml` | 构建、上传和发布静态站点。 |
| `dist-docs/` | 构建产物。线上验收以实际 Pages 响应为准。 |

### Task 1: 确定提交并验证文档

**Files**

- Read `docs/developers/deployment.md`、`.github/workflows/docs.yml`
- Check `docs/developers/`、`docs/plugin-protocol/` 和受影响下载源文件

**Interfaces**

- Consumes `gh api repos/Ive4/free-tv/commits/main --jq .sha` 与已约定的公开文档变更。
- Produces 目标提交 SHA、受影响的页面和下载内容清单，以及该提交的构建与文档检查结果。

- [ ] **Step 1 确定目标版本。** 用 `gh api repos/Ive4/free-tv/commits/main --jq .sha` 记录远端目标。用 `git status --short` 辨认工作区的进行中改动，用 `git show <SHA>:<path>` 读取目标版本。
- [ ] **Step 2 确定验收清单。** 从上次成功部署的 SHA 到目标 SHA 读取文档和下载源文件的差异。对每个受影响页面记录 URL 和应出现的新内容。协议与开发者资料改动同时确定对应的技能包成员。
- [ ] **Step 3 检查目标版本的产物。** 若该 SHA 已有成功工作流，核对其构建与测试步骤。需要构建新目标时，在目标提交的干净检出中设置 `FREE_TV_DOCS_BASE=/free-tv/`，运行 `pnpm docs:build` 和 `pnpm docs:test`。预期两条命令退出码均为 0，`dist-docs/build.json` 的 `base` 为 `/free-tv/`。

### Task 2: 发布并验收线上内容

**Files**

- Read `.github/workflows/docs.yml`、`scripts/build-docs.mjs`
- Verify 线上首页、受影响的子页面和 `downloads/free-tv-plugin-dev.zip`

**Interfaces**

- Consumes 任务 1 的目标 SHA、受影响路径与内容标记。
- Produces 对应 SHA 的成功运行地址、页面和下载验证结果。

- [ ] **Step 1 核对运行。** 列出该工作流在 `main` 上的运行并按 `headSha` 查找目标。重新读取远端 `main` 确认目标。已有成功部署的目标直接进入线上验收。

  ```powershell
  gh run list --repo Ive4/free-tv --workflow docs.yml --branch main --limit 15 --json databaseId,headSha,status,conclusion,url
  ```

- [ ] **Step 2 发起或接续部署。** 目标已有进行中的运行时，跟进该运行。需要发布且已有授权时，执行 `gh workflow run docs.yml --repo Ive4/free-tv --ref main`，记录新运行 ID。失败时使用 `gh run view <run-id> --repo Ive4/free-tv --log-failed` 定位失败步骤。
- [ ] **Step 3 核对实际部署。** 使用 `gh run view <run-id> --repo Ive4/free-tv --json headSha,status,conclusion,jobs,url`，确认 `headSha` 等于目标 SHA、`conclusion` 为 `success`、Deploy 步骤成功。
- [ ] **Step 4 验收线上页面和下载。** 对照任务 1 的清单检查 HTTP 200、正文标记和站点基础路径。对改变的下载文件或包内成员与目标提交比较，按构建脚本应用引用路径转换。当前协议出处更新使用以下断言。

  ```powershell
  if ($build.base -ne '/free-tv/') { throw 'Unexpected Pages base' }
  if (!$home.Content.Contains('HGHub 原始协议')) { throw 'Missing origin link' }
  if (!$protocol.Content.Contains('HPP 1.0 草案 · FreeTV 实现与扩展')) { throw 'Unexpected protocol revision' }
  if (!$implementation.Content.Contains('HGHub HPP 的实现与扩展')) { throw 'Unexpected implementation revision' }
  if ($packagedProtocol -cne $committedProtocol) { throw 'Unexpected protocol in the Agent zip' }
  ```

  从线上打开 `/free-tv/docs/plugin-protocol/README.html`、`/free-tv/docs/plugin-protocol/IMPLEMENTATION.html`。ZIP 对照 `references/protocol/README.md` 和 `references/protocol/IMPLEMENTATION.md`，提交内容转换 `../developers/` 为 `../` 并统一换行。若只读核对发现线上仍旧，定位运行、页面缓存或包内容的实际差异，再按同一 SHA 验收。
- [ ] **Step 5 记录结果。** 记录目标提交、成功运行 URL、核对过的线上内容和待处理项。清理为核对生成的临时下载。
