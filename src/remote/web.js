export function mountRemote(root, app) {
  const byId = id => root.querySelector("#" + id);
  const controls = byId("controls");
  const connect = byId("connect");
  const disconnect = byId("disconnect");
  const status = byId("status");
  const feedback = byId("feedback");
  const nowPlaying = byId("now-playing");
  const previousEpisode = byId("previous-episode");
  const nextEpisode = byId("next-episode");
  const playbackSpeed = byId("playback-speed");
  const playbackRate = byId("playback-rate");
  const showEpisodes = byId("show-episodes");
  const episodePicker = byId("episode-picker");
  const episodePage = byId("episode-page");
  const episodeChoices = byId("episode-choices");
  const loadEpisodes = byId("load-episodes");
  const text = byId("text");
  const publicAddress = byId("public");
  const bind = byId("bind");
  const sendText = byId("send-text");
  const voiceButton = byId("voice");
  const sources = byId("import-addresses");
  const publicSources = byId("import-public");
  const sendSources = byId("send-sources");
  const appTransfer = byId("app-transfer");
  const allPlugins = byId("transfer-all");
  const sendPlugins = byId("send-plugins");
  const code = app ? "" : location.hash.slice(1).split(".", 1)[0];
  if (!app && location.hash) history.replaceState(null, "", location.pathname);
  const lifetime = new AbortController();
  const listen = (element, event, handler) => element.addEventListener(event, handler, { signal: lifetime.signal });
  let token;
  let connected = !!app;
  let field;
  let playback;
  let loadingEpisodePage = false;
  const unknownPlayback = "00000000-0000-0000-0000-000000000000";
  let boundField;
  let privateDraft = false;
  let actionId = 0;
  let busy = false;
  let pluginChoices = [];
  let loadingPlugins = false;
  let speechAvailable = false;
  let timer;
  try {
    text.value = app ? app.readDraft() : sessionStorage.getItem("hghub-remote-draft") || "";
  } catch {
    // Private browser contexts may disable session storage.
  }

  async function request(path, body, playbackId, page) {
    if (app) return app.request(path, body, playbackId, page);
    const headers = { Accept: "application/json" };
    if (token) headers.Authorization = "Bearer " + token;
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const response = await fetch("/v1/" + path, {
      method: body === undefined ? "GET" : "POST",
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      cache: "no-store",
      signal: lifetime.signal,
    });
    if (response.status === 204) return null;
    const data = await response.json();
    if (!response.ok) throw data;
    return data;
  }

  function renderEpisodes() {
    const pageCount = Math.ceil(playback.total / playback.pageSize);
    episodePage.hidden = !(pageCount > 1);
    if (pageCount > 1) {
      episodePage.replaceChildren(...Array.from({ length: pageCount }, (_, page) => {
        const start = page * playback.pageSize;
        return new Option(`${start + 1}–${Math.min(start + playback.pageSize, playback.total)}`, String(page));
      }));
      episodePage.value = String(playback.page);
    }
    const buttons = document.createDocumentFragment();
    for (const episode of playback.episodes) {
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = episode.label;
      button.dataset.episodeIndex = String(episode.index);
      button.disabled = episode.locked || episode.index === playback.currentIndex;
      if (episode.index === playback.currentIndex) button.setAttribute("aria-current", "true");
      buttons.append(button);
    }
    episodeChoices.replaceChildren(buttons);
  }

  function updatePlayback(next) {
    if (playback?.id === next?.id && playback?.page === next?.page) return;
    if (playback?.title !== next?.title) {
      episodePicker.hidden = true;
      showEpisodes.setAttribute("aria-expanded", "false");
    }
    playback = next;
    nowPlaying.hidden = !next;
    if (!next) {
      episodeChoices.replaceChildren();
      return;
    }
    byId("playing-title").textContent = next.title;
    byId("playing-episode").textContent = next.episodeLabel;
    playbackSpeed.hidden = next.rate == null || !next.rates?.length;
    if (!playbackSpeed.hidden) {
      if (!playbackRate.options.length) {
        playbackRate.replaceChildren(...next.rates.map(rate => new Option(rate === 1 ? "1× · 正常" : `${rate}×`, String(rate))));
      }
      playbackRate.value = String(next.rate);
    }
    if (!episodePicker.hidden) renderEpisodes();
  }

  function updateControls() {
    const stale = !!field && text.value !== "" && field.id !== boundField;
    const appOnly = !app && field?.appOnly;
    byId("target").textContent = appOnly ? "「" + field.label + "」请使用已配对的手机 App 填写。" : field
      ? (stale ? "目标已变化，当前选中「" : "电视正在等待输入「") + field.label + "」。"
      : "请先在电视上选中要填写的输入框。";
    text.disabled = !!appOnly;
    text.classList.toggle("masked-draft", privateDraft || !!(app && field?.appOnly));
    bind.hidden = !stale || !!appOnly;
    sendText.disabled = busy || !field || stale || !!appOnly || !text.value.trim() || (!app && !publicAddress.checked);
    if (app) {
      previousEpisode.disabled = busy || !playback?.previous;
      nextEpisode.disabled = busy || !playback?.next;
      playbackRate.disabled = busy || playback?.rate == null;
      showEpisodes.disabled = !playback?.episodes.length && !playback?.more;
      episodeChoices.disabled = busy || loadingEpisodePage || !playback?.selectable;
      episodePage.disabled = loadingEpisodePage;
      loadEpisodes.hidden = !playback?.more || (playback.page + 1) * playback.pageSize < playback.total;
      loadEpisodes.disabled = busy || loadingEpisodePage;
      const selected = pluginChoices.filter(choice => choice.checked).length;
      allPlugins.checked = selected > 0 && selected === pluginChoices.length;
      allPlugins.indeterminate = selected > 0 && selected < pluginChoices.length;
      allPlugins.disabled = busy;
      sendPlugins.disabled = busy || selected === 0;
      for (const choice of pluginChoices) choice.disabled = busy;
    } else {
      sendSources.disabled = busy || !publicSources.checked || !sources.value.trim();
    }
  }

  function end(message) {
    token = undefined;
    connected = false;
    field = undefined;
    if (app) updatePlayback(null);
    clearTimeout(timer);
    if (privateDraft) text.value = "";
    controls.hidden = true;
    disconnect.hidden = true;
    status.textContent = message;
    if (!app && text.value) {
      byId("retained-text").value = text.value;
      byId("retained-draft").hidden = false;
    }
    if (!app && sources.value.trim()) {
      byId("retained-addresses").value = sources.value;
      byId("retained-import").hidden = false;
    }
    app?.onClose(message);
  }

  function disconnected(error) {
    if (app && error?.code === "offline") {
      end((busy ? "连接中断，电视未确认操作结果。" : "与电视的连接已中断。") + (privateDraft ? "请重新连接。" : "草稿已保留，请重新连接。"));
      return true;
    }
    if (error?.code !== "disconnected") return false;
    end(app ? (privateDraft ? "电视已断开，请返回设备列表重新连接。" : "电视已断开，草稿已保留。请返回设备列表重新连接。") : "电视已断开，草稿已保留，请重新扫码。");
    return true;
  }

  async function refresh() {
    if (!connected || lifetime.signal.aborted) return;
    try {
      const knownPlayback = app ? playback?.id ?? unknownPlayback : undefined;
      const snapshot = await request("state", undefined, knownPlayback, episodePicker.hidden ? undefined : playback?.page);
      if (!connected || lifetime.signal.aborted) return;
      field = snapshot.field;
      if (!text.value) boundField = field?.id;
      if (app) {
        appTransfer.hidden = snapshot.pluginTransfer !== true;
        if ("playback" in snapshot) updatePlayback(snapshot.playback);
      }
      updateControls();
      status.textContent = app ? "已连接" : "已连接电视";
    } catch (error) {
      if (connected && !lifetime.signal.aborted && !disconnected(error)) {
        status.textContent = "暂时无法联系电视，正在检查连接…";
      }
    }
    if (connected && !lifetime.signal.aborted) timer = setTimeout(refresh, 900);
  }

  async function join(takeover) {
    const prompt = byId("takeover");
    connect.hidden = true;
    prompt.hidden = true;
    try {
      const session = await request("redeem", { code, takeover });
      token = session.token;
      connected = true;
      controls.hidden = false;
      disconnect.hidden = false;
      await refresh();
    } catch (error) {
      if (error?.code === "occupied" && error.takeover) {
        prompt.dataset.takeover = error.takeover;
        prompt.hidden = false;
        byId("cancel-takeover").focus();
      } else {
        end(error?.message || "连接失败，请重新扫码。");
      }
    }
  }

  if (!app) {
    byId("batch-import").hidden = false;
    const prompt = byId("takeover");
    listen(connect, "submit", event => { event.preventDefault(); void join(); });
    listen(prompt, "submit", event => { event.preventDefault(); void join(prompt.dataset.takeover); });
    listen(byId("cancel-takeover"), "click", () => {
      prompt.hidden = true;
      delete prompt.dataset.takeover;
      connect.hidden = false;
      connect.querySelector("button").focus();
    });
  }

  listen(disconnect, "click", async () => {
    try {
      await request("disconnect", {});
      end(app ? (privateDraft ? "已断开。" : "已断开，草稿已保留。") : "已断开，草稿已保留。重新扫码可继续。");
    } catch (error) {
      if (connected && !disconnected(error)) status.textContent = error?.message || "未确认电视是否已断开。";
    }
  });

  async function send(action) {
    if (!connected || busy) return;
    busy = true;
    updateControls();
    feedback.textContent = "正在发送…";
    try {
      const result = await request("action", { id: ++actionId, action });
      feedback.textContent = result.message;
    } catch (error) {
      if (!disconnected(error)) feedback.textContent = error?.message || "电视未确认操作结果。";
    } finally {
      busy = false;
      updateControls();
    }
  }

  const search = byId("search");
  const queryInput = byId("query");
  const searchToggle = byId("search-toggle");
  if (searchToggle) {
    search.hidden = true;
    searchToggle.hidden = false;
    listen(searchToggle, "click", () => {
      search.hidden = !search.hidden;
      searchToggle.setAttribute("aria-expanded", String(!search.hidden));
      if (!search.hidden) queryInput.focus();
    });
  }
  listen(search, "submit", event => {
    event.preventDefault();
    const query = queryInput.value.trim();
    if (query) void send({ kind: "search", query });
  });

  listen(text, "input", () => {
    if (app) {
      privateDraft = text.value !== "" && (privateDraft || !!field?.appOnly);
      app.writeDraft(privateDraft ? "" : text.value);
    } else {
      publicAddress.checked = false;
      try { sessionStorage.setItem("hghub-remote-draft", text.value); } catch { /* keep the in-page draft */ }
    }
    if (boundField === undefined) boundField = field?.id;
    updateControls();
  });
  listen(publicAddress, "change", updateControls);
  listen(bind, "click", () => {
    boundField = field?.id;
    if (app && field?.appOnly) {
      privateDraft = true;
      app.writeDraft("");
    }
    updateControls();
  });
  listen(byId("fill"), "submit", event => {
    event.preventDefault();
    if (!sendText.disabled && field) {
      void send({ kind: "fill", field: field.id, value: text.value, public: publicAddress.checked });
    }
  });
  for (const button of root.querySelectorAll("[data-move], [data-action]")) {
    listen(button, "click", () => {
      const { move, action } = button.dataset;
      void send(move ? { kind: "move", direction: move } : { kind: action });
    });
  }

  if (app) {
    controls.hidden = false;
    disconnect.hidden = false;
    byId("public-note").hidden = true;
    publicAddress.closest("label").hidden = true;
    listen(previousEpisode, "click", () => void send({ kind: "episode", direction: "previous", playback: playback.id }));
    listen(nextEpisode, "click", () => void send({ kind: "episode", direction: "next", playback: playback.id }));
    listen(playbackRate, "change", () => {
      const rate = Number(playbackRate.value);
      playbackRate.value = String(playback.rate);
      void send({ kind: "setRate", rate, playback: playback.id });
    });
    listen(showEpisodes, "click", () => {
      episodePicker.hidden = !episodePicker.hidden;
      showEpisodes.setAttribute("aria-expanded", String(!episodePicker.hidden));
      if (!episodePicker.hidden) {
        renderEpisodes();
        episodeChoices.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest" });
      }
    });
    listen(episodePage, "change", async () => {
      const shown = playback;
      loadingEpisodePage = true;
      updateControls();
      try {
        const snapshot = await request("state", undefined, unknownPlayback, Number(episodePage.value));
        if (playback === shown && snapshot.playback?.id === shown.id) updatePlayback(snapshot.playback);
      } catch (error) {
        if (connected && !lifetime.signal.aborted && !disconnected(error)) feedback.textContent = error?.message || "无法读取分集。";
      } finally {
        loadingEpisodePage = false;
        if (playback) episodePage.value = String(playback.page);
        updateControls();
      }
    });
    listen(episodeChoices, "click", event => {
      const button = event.target.closest("button[data-episode-index]");
      if (button) void send({ kind: "selectEpisode", index: Number(button.dataset.episodeIndex), playback: playback.id });
    });
    listen(loadEpisodes, "click", () => void send({ kind: "loadEpisodes", playback: playback.id }));
    const list = byId("transfer-list");
    listen(appTransfer, "toggle", async () => {
      if (!appTransfer.open || loadingPlugins) return;
      loadingPlugins = true;
      const selected = new Set(pluginChoices.filter(choice => choice.checked).map(choice => choice.value));
      pluginChoices = [];
      allPlugins.closest("label").hidden = true;
      list.textContent = "正在读取已安装插件…";
      updateControls();
      try {
        const plugins = await app.listPlugins();
        if (lifetime.signal.aborted) return;
        list.replaceChildren();
        for (const { id, name, version } of plugins) {
          const label = document.createElement("label");
          label.className = "public";
          const choice = document.createElement("input");
          choice.type = "checkbox";
          choice.value = id;
          choice.checked = selected.has(id);
          label.append(choice, document.createTextNode(`${name} · ${version}`));
          list.append(label);
          pluginChoices.push(choice);
        }
        allPlugins.closest("label").hidden = plugins.length === 0;
        if (!plugins.length) list.textContent = "手机上还没有安装插件。";
      } catch (error) {
        list.textContent = error?.message || "无法读取已安装插件，请重新展开。";
      } finally {
        loadingPlugins = false;
        updateControls();
      }
    });
    listen(list, "change", updateControls);
    listen(allPlugins, "change", () => {
      for (const choice of pluginChoices) choice.checked = allPlugins.checked;
      updateControls();
    });
    listen(byId("transfer-plugins"), "submit", event => {
      event.preventDefault();
      if (sendPlugins.disabled) return;
      const ids = pluginChoices.filter(choice => choice.checked).map(choice => choice.value);
      void send({ kind: "transferPlugins", ids });
    });
    listen(voiceButton, "click", async () => {
      if (!speechAvailable) {
        app.openVoiceSettings();
        return;
      }
      voiceButton.disabled = true;
      try {
        const transcript = await app.voice();
        if (!transcript?.trim() || !connected || lifetime.signal.aborted) return;
        let action = app.parseIntent(transcript);
        if (!action) {
          const { field: target } = await request("state");
          if (!connected || lifetime.signal.aborted) return;
          if (target) action = { kind: "fill", field: target.id, value: transcript, public: false };
        }
        if (action) await send(action);
        else feedback.textContent = "没有匹配到指令。选中电视上的输入框后，可以用语音填字。";
      } catch (error) {
        if (!connected || lifetime.signal.aborted || disconnected(error)) return;
        feedback.textContent = error?.message || "语音暂不可用，请重试。";
      } finally {
        voiceButton.disabled = false;
      }
    });
    setCapabilities(app.smartCommands, app.speechEnabled);
    void refresh();
  } else {
    listen(sources, "input", () => {
      publicSources.checked = false;
      updateControls();
    });
    listen(publicSources, "change", updateControls);
    listen(byId("import-sources"), "submit", event => {
      event.preventDefault();
      if (sendSources.disabled) return;
      const locations = [...new Set(sources.value.split("\n").map(line => line.trim()).filter(Boolean))];
      if (locations.length > 500 || new TextEncoder().encode(locations.join("\n")).length >= 16_384) {
        feedback.textContent = "一次最多发送 500 个地址，地址总长度需小于 16 KiB。";
        return;
      }
      for (const location of locations) {
        try {
          const address = new URL(location);
          if (/^https?:\/\//i.test(location) && address.host) continue;
        } catch {
          // Display the same input error for invalid URLs and unsupported schemes.
        }
        feedback.textContent = "每行填写一个有效的 HTTP 或 HTTPS 地址。";
        return;
      }
      void send({ kind: "prepareImport", locations, public: publicSources.checked });
    });
    status.textContent = code ? "" : "请扫描电视上的二维码。";
    connect.hidden = !code;
  }

  function setCapabilities(smartCommands, speechEnabled) {
    speechAvailable = !!app && smartCommands && speechEnabled;
    voiceButton.hidden = !app;
    voiceButton.setAttribute("aria-label", speechAvailable ? "语音" : "语音设置");
  }

  return {
    dispose() { lifetime.abort(); clearTimeout(timer); },
    setCapabilities,
  };
}

const browser = document.querySelector("[data-remote-surface]");
if (browser) mountRemote(browser);
