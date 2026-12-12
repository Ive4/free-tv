use super::distribution::{origin_address, Candidate, InstalledSummary, VersionRelation};
use super::source_health::SourceCheck;
use super::*;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const MAX_DIFF_SOURCE_LINES: usize = 2500;
const MAX_DIFF_LINE_CHARS: usize = 1000;
const MAX_LCS_CELLS: usize = 500_000;
const MAX_DIFF_OUTPUT_LINES: usize = 160;
const MAX_DIFF_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_HOST_ITEMS: usize = 20;
const DIFF_CONTEXT_LINES: usize = 2;

static ORIGIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[A-Za-z0-9.-]+(?::\d+)?").unwrap());

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaChange {
    pub field: String,
    pub label: String,
    pub installed: String,
    pub candidate: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub common_count: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: &'static str,
    pub text: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeDiff {
    pub minified: bool,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub truncated: bool,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportComparison {
    pub id: String,
    pub name: String,
    pub candidate_version: String,
    pub installed_version: String,
    pub version_relation: VersionRelation,
    pub same_code: bool,
    pub code_size_installed: usize,
    pub code_size_candidate: usize,
    pub installed: InstalledSummary,
    pub candidate_origin: String,
    pub recommendation: &'static str,
    pub reasons: Vec<String>,
    pub meta_changes: Vec<MetaChange>,
    pub host_changes: HostChanges,
    pub diff: CodeDiff,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeSideCheck {
    pub version: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<SourceCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<PluginError>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<String>,
    pub duration_ms: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeCompareResult {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub installed: ProbeSideCheck,
    pub candidate: ProbeSideCheck,
    pub verdict: &'static str,
    pub verdict_message: String,
    pub sandbox_note: String,
}

impl PluginManager {
    async fn resolve_candidate_for_compare(
        &self,
        token: &str,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<(Candidate, String, Meta)> {
        let candidate = self.distribution.get_pending_candidate(token, key)?;
        if let Some(error) = &candidate.info.error {
            return Err(error.clone());
        }
        let code = if let Some(code) = &candidate.code {
            code.clone()
        } else {
            let code = self.candidate_code(&candidate, cancel).await?;
            self.distribution.cache_candidate_code(token, key, &code);
            code
        };
        let meta = Self::inspect_document(&code).await?;
        if candidate
            .expected
            .as_ref()
            .is_some_and(|(id, version)| id != &meta.id || version != &meta.version)
        {
            return Err(PluginError::invalid(
                if candidate.origin.kind == crate::miru::KIND {
                    "Miru 扩展的包名或版本与索引不一致"
                } else {
                    "文件的 id 或 version 与列表不一致"
                },
            ));
        }
        Ok((candidate, code, meta))
    }

    pub async fn compare_import(
        &self,
        token: &str,
        key: &str,
        request_id: &str,
    ) -> Result<ImportComparison> {
        let op = self.distribution.begin(request_id)?;
        let (candidate, candidate_code, candidate_meta) = self
            .resolve_candidate_for_compare(token, key, &op.cancel)
            .await?;
        let installed_id = candidate
            .replaces_id
            .as_deref()
            .unwrap_or(&candidate_meta.id);
        let plugin = self
            .plugins
            .read()
            .await
            .get(installed_id)
            .cloned()
            .ok_or_else(|| PluginError::invalid("该插件尚未安装，无需对比"))?;
        let (installed_meta, installed_summary, installed_code) = {
            let p = plugin.lock().await;
            let installed_code =
                std::fs::read_to_string(self.root.join(installed_id).join("plugin.js"))?;
            let summary =
                self.installed_summary_from_guard(&p, &candidate.origin, Some(&candidate_code));
            (p.entry.meta.clone(), summary, installed_code)
        };
        let relation = match model::version(&candidate_meta.version)?
            .cmp(&model::version(&installed_meta.version)?)
        {
            std::cmp::Ordering::Less => VersionRelation::Downgrade,
            std::cmp::Ordering::Greater => VersionRelation::Upgrade,
            std::cmp::Ordering::Equal => VersionRelation::Same,
        };
        let same_code = installed_summary.same_code.unwrap_or_else(|| {
            crate::disk_cache::digest(&candidate_code) == crate::disk_cache::digest(&installed_code)
        });
        let meta_changes = diff_meta(&installed_meta, &candidate_meta);
        let host_changes = diff_hosts(&installed_code, &candidate_code);
        let diff = diff_code(&installed_code, &candidate_code);

        let installed_broken = installed_summary.source_invalid
            || matches!(installed_summary.status.as_str(), "failed" | "incompatible")
            || installed_summary
                .source_check
                .as_ref()
                .is_some_and(SourceCheck::is_unavailable);
        let installed_ok = installed_summary
            .source_check
            .as_ref()
            .is_some_and(SourceCheck::is_available);

        let mut reasons = Vec::new();
        let recommendation = if same_code {
            reasons.push("两份代码内容完全一致，仅版本号或来源记录不同，通常无需覆盖".into());
            "keep"
        } else if installed_broken {
            reasons.push("当前已安装版本存在运行异常、不兼容或已标记无效，可对比后尝试覆盖".into());
            "consider"
        } else if relation == VersionRelation::Downgrade && installed_ok {
            reasons.push("当前已安装版本抽查可用且版本号更高，直接覆盖可能导致功能回退".into());
            "keep"
        } else {
            reasons.push("版本号高低不代表实际可用性，建议查看变更或先做隔离试测再决定".into());
            "neutral"
        };
        if !installed_summary.same_origin {
            reasons.push("待导入来源与当前已安装来源不同".into());
        }
        if installed_summary.has_site_override || installed_summary.image_rule_count > 0 {
            reasons.push("当前插件包含自定义站点或图片修复规则，覆盖后将继续保留".into());
        }
        reasons.push("覆盖会保留插件存储、设置与片库记录，并自动保存原版本快照供随时回退".into());

        Ok(ImportComparison {
            id: candidate_meta.id,
            name: candidate_meta.name,
            candidate_version: candidate_meta.version,
            installed_version: installed_meta.version,
            version_relation: relation,
            same_code,
            code_size_installed: installed_code.len(),
            code_size_candidate: candidate_code.len(),
            installed: installed_summary,
            candidate_origin: origin_address(&candidate.origin).to_owned(),
            recommendation,
            reasons,
            meta_changes,
            host_changes,
            diff,
        })
    }

    pub async fn probe_compare_import(
        self: &Arc<Self>,
        token: &str,
        key: &str,
        query: Option<&str>,
        timeout_sec: Option<u64>,
        recheck_installed: bool,
        request_id: &str,
    ) -> Result<ProbeCompareResult> {
        let query = query.map(str::trim).filter(|value| !value.is_empty());
        if query.is_some_and(|value| value.chars().count() > 200) {
            return Err(PluginError::invalid("检测片名不能超过 200 字"));
        }
        let timeout = Duration::from_secs(timeout_sec.unwrap_or(12).clamp(1, 60));
        let op = self.distribution.begin(request_id)?;
        let (candidate, candidate_code, candidate_meta) = self
            .resolve_candidate_for_compare(token, key, &op.cancel)
            .await?;

        let installed_id = candidate
            .replaces_id
            .as_deref()
            .unwrap_or(&candidate_meta.id);
        let plugin = self.get(installed_id).await?;
        let (
            installed_info,
            installed_proxy,
            installed_effective_enabled,
            installed_saved_query,
            installed_source_invalid,
        ) = {
            let mut p = plugin.lock().await;
            if candidate_meta.kind == "resolver"
                && p.entry.effective_enabled()
                && p.worker.is_none()
                && p.error.is_none()
                && p.source_error.is_none()
            {
                self.initialize_if_needed(&mut p).await;
            }
            let info = self.info(&p);
            (
                info,
                p.entry.proxy_mode,
                p.entry.effective_enabled(),
                p.entry.source_check_query.clone(),
                p.entry.source_invalid,
            )
        };
        let effective_query = query.or(installed_saved_query.as_deref()).map(str::to_owned);

        let mut resolvers = Vec::new();
        if candidate_meta.kind != "resolver" {
            let plugins = self
                .plugins
                .read()
                .await
                .values()
                .cloned()
                .collect::<Vec<_>>();
            for item in plugins {
                let p = item.lock().await;
                if p.entry.meta.id != candidate_meta.id
                    && p.entry.meta.kind == "resolver"
                    && p.entry.effective_enabled()
                    && p.entry.usable
                {
                    if let Ok(code) =
                        std::fs::read_to_string(self.root.join(&p.entry.meta.id).join("plugin.js"))
                    {
                        resolvers.push((
                            code,
                            p.entry.source.clone(),
                            p.entry.origin.clone(),
                            p.entry.proxy_mode,
                        ));
                    }
                }
            }
        }

        let temp_dir = tempfile::tempdir()?;
        let sandbox = Arc::new(PluginManager::with_mode(
            temp_dir.path().to_path_buf(),
            self.strict,
        )?);
        sandbox
            .configure_media(self.media_capabilities_snapshot())
            .await?;

        let sandbox_req_id = uuid::Uuid::new_v4().to_string();
        let installed_req_id = uuid::Uuid::new_v4().to_string();
        let cancel_bridge = {
            let cancel = op.cancel.clone();
            let sandbox_clone = sandbox.clone();
            let manager_clone = Arc::clone(self);
            let sandbox_req = sandbox_req_id.clone();
            let installed_req = installed_req_id.clone();
            tokio::spawn(async move {
                cancel.cancelled().await;
                sandbox_clone.cancel(&sandbox_req).await;
                manager_clone.cancel(&installed_req).await;
            })
        };

        let sandbox_fut = Box::pin(async {
            let started = Instant::now();
            for (r_code, r_source, r_origin, r_proxy) in resolvers {
                if op.cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let _ = sandbox
                    .install_sandbox_plugin(r_code, r_source, r_origin, r_proxy, true, &op.cancel)
                    .await;
            }
            let cand_origin = (candidate.origin.kind != "paste").then_some(candidate.origin.clone());
            let cand_source = cand_origin
                .as_ref()
                .map(|o| o.manifest.as_ref().unwrap_or(&o.location).clone());
            let cand_info = sandbox
                .install_sandbox_plugin(
                    candidate_code,
                    cand_source,
                    cand_origin,
                    installed_proxy,
                    true,
                    &op.cancel,
                )
                .await?;
            if candidate_meta.kind == "resolver" {
                let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                return Ok(ProbeSideCheck {
                    version: cand_info.meta.version,
                    status: cand_info.status,
                    check: None,
                    error: cand_info.error,
                    methods: cand_info.methods,
                    matches: cand_info.meta.matches,
                    duration_ms,
                });
            }
            if cand_info.error.is_some() {
                let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                return Ok(ProbeSideCheck {
                    version: cand_info.meta.version,
                    status: cand_info.status,
                    check: None,
                    error: cand_info.error,
                    methods: cand_info.methods,
                    matches: cand_info.meta.matches,
                    duration_ms,
                });
            }
            match sandbox
                .check_source(
                    &candidate_meta.id,
                    &sandbox_req_id,
                    effective_query.as_deref(),
                    timeout,
                )
                .await
            {
                Ok(update) => {
                    let duration_ms = update
                        .check
                        .duration_ms()
                        .unwrap_or_else(|| started.elapsed().as_millis().min(u64::MAX as u128) as u64);
                    Ok(ProbeSideCheck {
                        version: cand_info.meta.version,
                        status: "ready".into(),
                        check: Some(update.check),
                        error: None,
                        methods: cand_info.methods,
                        matches: cand_info.meta.matches,
                        duration_ms,
                    })
                }
                Err(error) if error.code == "CANCELLED" => Err(error),
                Err(error) => {
                    let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    Ok(ProbeSideCheck {
                        version: cand_info.meta.version,
                        status: cand_info.status,
                        check: None,
                        error: Some(error),
                        methods: cand_info.methods,
                        matches: cand_info.meta.matches,
                        duration_ms,
                    })
                }
            }
        });

        let installed_fut = Box::pin(async {
            if candidate_meta.kind == "resolver" {
                return Ok(ProbeSideCheck {
                    version: installed_info.meta.version.clone(),
                    status: installed_info.status.clone(),
                    check: None,
                    error: installed_info.error.clone(),
                    methods: installed_info.methods.clone(),
                    matches: installed_info.meta.matches.clone(),
                    duration_ms: 0,
                });
            }
            if !recheck_installed {
                if let Some(existing_check) = installed_info.source_check.clone() {
                    let duration_ms = existing_check.duration_ms().unwrap_or(0);
                    return Ok(ProbeSideCheck {
                        version: installed_info.meta.version.clone(),
                        status: installed_info.status.clone(),
                        check: Some(existing_check),
                        error: installed_info.error.clone(),
                        methods: installed_info.methods.clone(),
                        matches: installed_info.meta.matches.clone(),
                        duration_ms,
                    });
                }
            }
            if !installed_effective_enabled {
                return Ok(ProbeSideCheck {
                    version: installed_info.meta.version.clone(),
                    status: "disabled".into(),
                    check: None,
                    error: installed_info.error.clone(),
                    methods: installed_info.methods.clone(),
                    matches: installed_info.meta.matches.clone(),
                    duration_ms: 0,
                });
            }
            let started = Instant::now();
            match self
                .check_source(
                    installed_id,
                    &installed_req_id,
                    effective_query.as_deref(),
                    timeout,
                )
                .await
            {
                Ok(update) => {
                    let latest_info = {
                        let p = plugin.lock().await;
                        self.info(&p)
                    };
                    let duration_ms = update
                        .check
                        .duration_ms()
                        .unwrap_or_else(|| started.elapsed().as_millis().min(u64::MAX as u128) as u64);
                    Ok(ProbeSideCheck {
                        version: latest_info.meta.version,
                        status: latest_info.status,
                        check: Some(update.check),
                        error: latest_info.error,
                        methods: latest_info.methods,
                        matches: latest_info.meta.matches,
                        duration_ms,
                    })
                }
                Err(error) if error.code == "CANCELLED" => Err(error),
                Err(error) => {
                    let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    Ok(ProbeSideCheck {
                        version: installed_info.meta.version.clone(),
                        status: installed_info.status.clone(),
                        check: None,
                        error: Some(error),
                        methods: installed_info.methods.clone(),
                        matches: installed_info.meta.matches.clone(),
                        duration_ms,
                    })
                }
            }
        });

        let (sandbox_res, installed_res) = tokio::join!(sandbox_fut, installed_fut);
        cancel_bridge.abort();
        sandbox.stop_all_workers_and_wait().await;
        drop(sandbox);
        drop(temp_dir);

        if op.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let candidate_side = sandbox_res?;
        let installed_side = installed_res?;

        let (verdict, verdict_message, sandbox_note) = if candidate_meta.kind == "resolver" {
            let inst_ok = installed_side.status == "ready" && installed_side.error.is_none();
            let cand_ok = candidate_side.status == "ready" && candidate_side.error.is_none();
            let (verdict, msg) = if cand_ok && !inst_ok {
                (
                    "prefer_candidate",
                    "待导入解析器在沙箱中初始化就绪，当前版本存在运行异常".to_owned(),
                )
            } else if inst_ok && !cand_ok {
                (
                    "prefer_installed",
                    "当前解析器初始化就绪，待导入版本初始化失败".to_owned(),
                )
            } else if cand_ok && inst_ok {
                (
                    "tie",
                    "两个解析器均初始化就绪，可结合匹配的站点规则决定".to_owned(),
                )
            } else {
                (
                    "inconclusive",
                    "两个解析器当前均未能正常就绪".to_owned(),
                )
            };
            (
                verdict,
                msg,
                "解析器无法单独抽查片源，已在隔离沙箱中验证初始化与站点匹配规则".to_owned(),
            )
        } else {
            let cand_ok = candidate_side
                .check
                .as_ref()
                .is_some_and(SourceCheck::is_available)
                && candidate_side.error.is_none();
            let inst_ok = !installed_source_invalid
                && !matches!(installed_side.status.as_str(), "failed" | "incompatible")
                && installed_side
                    .check
                    .as_ref()
                    .is_some_and(SourceCheck::is_available);
            let (verdict, msg) = if cand_ok && !inst_ok {
                (
                    "prefer_candidate",
                    "待导入版本在隔离试测中可用，当前版本异常或未通过抽查".to_owned(),
                )
            } else if inst_ok && !cand_ok {
                (
                    "prefer_installed",
                    "当前版本抽查可用，待导入版本未通过隔离试测".to_owned(),
                )
            } else if cand_ok && inst_ok {
                (
                    "tie",
                    format!(
                        "两者均抽查可用（当前 {}ms · 待导入 {}ms）",
                        installed_side.duration_ms, candidate_side.duration_ms
                    ),
                )
            } else {
                (
                    "inconclusive",
                    "两个版本均未形成可用结论（可能受登录态、私有配置或上游状态影响）".to_owned(),
                )
            };
            (
                verdict,
                msg,
                "试测在隔离空会话中运行，不改动当前插件数据；依赖账号登录或私有设置的源请覆盖后点击「立即抽查」".to_owned(),
            )
        };

        Ok(ProbeCompareResult {
            id: candidate_meta.id,
            name: candidate_meta.name,
            kind: candidate_meta.kind,
            installed: installed_side,
            candidate: candidate_side,
            verdict,
            verdict_message,
            sandbox_note,
        })
    }
}

fn format_opt_str(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("无")
        .to_owned()
}

fn format_str_list(values: &[String]) -> String {
    if values.is_empty() {
        "无".into()
    } else {
        values.join("、")
    }
}

fn format_headers(headers: &BTreeMap<String, String>) -> String {
    if headers.is_empty() {
        "无".into()
    } else {
        headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn format_settings_keys(settings: &[Value]) -> String {
    let keys: Vec<&str> = settings
        .iter()
        .filter_map(|item| item["key"].as_str())
        .collect();
    if keys.is_empty() {
        "无".into()
    } else {
        keys.join(", ")
    }
}

fn diff_meta(installed: &Meta, candidate: &Meta) -> Vec<MetaChange> {
    let mut changes = Vec::new();
    let mut push = |field: &str, label: &str, a: String, b: String| {
        if a != b {
            changes.push(MetaChange {
                field: field.into(),
                label: label.into(),
                installed: a,
                candidate: b,
            });
        }
    };
    push(
        "name",
        "名称",
        installed.name.clone(),
        candidate.name.clone(),
    );
    push(
        "version",
        "版本",
        format!("v{}", installed.version),
        format!("v{}", candidate.version),
    );
    push(
        "kind",
        "类型",
        installed.kind.clone(),
        candidate.kind.clone(),
    );
    push(
        "author",
        "作者",
        format_opt_str(Some(&installed.author)),
        format_opt_str(Some(&candidate.author)),
    );
    push(
        "homepage",
        "主页",
        format_opt_str(installed.homepage.as_deref()),
        format_opt_str(candidate.homepage.as_deref()),
    );
    push(
        "updateUrl",
        "更新地址",
        format_opt_str(installed.update_url.as_deref()),
        format_opt_str(candidate.update_url.as_deref()),
    );
    push(
        "description",
        "简介",
        format_opt_str(Some(&installed.description)),
        format_opt_str(Some(&candidate.description)),
    );
    push(
        "matches",
        "解析匹配规则",
        format_str_list(&installed.matches),
        format_str_list(&candidate.matches),
    );
    push(
        "allowInsecureHttp",
        "允许 HTTP",
        if installed.allow_insecure_http { "是" } else { "否" }.into(),
        if candidate.allow_insecure_http { "是" } else { "否" }.into(),
    );
    push(
        "defaultHeaders",
        "默认媒体请求头",
        format_headers(&installed.default_headers),
        format_headers(&candidate.default_headers),
    );
    push(
        "settings",
        "设置项",
        format_settings_keys(&installed.settings),
        format_settings_keys(&candidate.settings),
    );
    changes
}

fn extract_origins(code: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for matched in ORIGIN_RE.find_iter(code) {
        let raw = matched.as_str().trim_end_matches('.');
        if let Ok(parsed) = url::Url::parse(raw) {
            if let Some(host) = parsed.host_str() {
                let mut origin = format!("{}://{}", parsed.scheme().to_ascii_lowercase(), host.to_ascii_lowercase());
                if let Some(port) = parsed.port() {
                    origin.push_str(&format!(":{port}"));
                }
                set.insert(origin);
            }
        }
    }
    set
}

fn diff_hosts(installed_code: &str, candidate_code: &str) -> HostChanges {
    let installed_hosts = extract_origins(installed_code);
    let candidate_hosts = extract_origins(candidate_code);
    let common_count = installed_hosts.intersection(&candidate_hosts).count();
    let added = candidate_hosts
        .difference(&installed_hosts)
        .take(MAX_HOST_ITEMS)
        .cloned()
        .collect();
    let removed = installed_hosts
        .difference(&candidate_hosts)
        .take(MAX_HOST_ITEMS)
        .cloned()
        .collect();
    HostChanges {
        added,
        removed,
        common_count,
    }
}

fn diff_code(installed_code: &str, candidate_code: &str) -> CodeDiff {
    let a: Vec<&str> = installed_code.lines().collect();
    let b: Vec<&str> = candidate_code.lines().collect();
    let minified = a.len() > MAX_DIFF_SOURCE_LINES
        || b.len() > MAX_DIFF_SOURCE_LINES
        || a.iter().any(|l| l.chars().count() > MAX_DIFF_LINE_CHARS)
        || b.iter().any(|l| l.chars().count() > MAX_DIFF_LINE_CHARS);
    if minified {
        return CodeDiff {
            minified: true,
            added_lines: 0,
            removed_lines: 0,
            truncated: false,
            lines: Vec::new(),
        };
    }

    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];
    if a_mid.is_empty() && b_mid.is_empty() {
        return CodeDiff {
            minified: false,
            added_lines: 0,
            removed_lines: 0,
            truncated: false,
            lines: Vec::new(),
        };
    }

    let mut ops: Vec<(&'static str, &str)> = Vec::new();
    for line in &a[..prefix] {
        ops.push(("context", *line));
    }

    if a_mid.len().saturating_mul(b_mid.len()) <= MAX_LCS_CELLS {
        let m = a_mid.len();
        let n = b_mid.len();
        let stride = n + 1;
        let mut dp = vec![0u32; (m + 1) * stride];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let mut i = 0;
        let mut j = 0;
        while i < m && j < n {
            if a_mid[i] == b_mid[j] {
                ops.push(("context", a_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                ops.push(("remove", a_mid[i]));
                i += 1;
            } else {
                ops.push(("add", b_mid[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(("remove", a_mid[i]));
            i += 1;
        }
        while j < n {
            ops.push(("add", b_mid[j]));
            j += 1;
        }
    } else {
        for line in a_mid {
            ops.push(("remove", *line));
        }
        for line in b_mid {
            ops.push(("add", *line));
        }
    }

    for line in &a[a.len() - suffix..] {
        ops.push(("context", *line));
    }

    let mut added_lines = 0usize;
    let mut removed_lines = 0usize;
    let mut keep = vec![false; ops.len()];
    for (idx, (kind, _)) in ops.iter().enumerate() {
        if *kind != "context" {
            if *kind == "add" {
                added_lines += 1;
            } else {
                removed_lines += 1;
            }
            let start = idx.saturating_sub(DIFF_CONTEXT_LINES);
            let end = (idx + DIFF_CONTEXT_LINES + 1).min(ops.len());
            for flag in &mut keep[start..end] {
                *flag = true;
            }
        }
    }

    let mut lines = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    for ((kind, text), visible) in ops.into_iter().zip(keep) {
        if !visible {
            continue;
        }
        if lines.len() >= MAX_DIFF_OUTPUT_LINES || bytes + text.len() > MAX_DIFF_OUTPUT_BYTES {
            truncated = true;
            break;
        }
        bytes += text.len();
        lines.push(DiffLine {
            kind,
            text: text.to_owned(),
        });
    }

    CodeDiff {
        minified: false,
        added_lines,
        removed_lines,
        truncated,
        lines,
    }
}
