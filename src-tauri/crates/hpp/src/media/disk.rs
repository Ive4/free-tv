use super::*;
use crate::disk_cache::{Entry, Metadata, Ticket};
use axum::http::HeaderValue;

fn response_builder_from(status: StatusCode, headers: &HeaderMap) -> axum::http::response::Builder {
    let mut response = Response::builder()
        .status(status)
        .header("cache-control", "no-store");
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "etag",
        "last-modified",
    ] {
        if let Some(value) = headers.get(name) {
            response = response.header(name, value);
        }
    }
    response
}

fn response_builder(upstream: &reqwest::Response) -> axum::http::response::Builder {
    response_builder_from(upstream.status(), upstream.headers())
}

fn preserved_304_headers(upstream: &HeaderMap, saved: &Metadata) -> HeaderMap {
    let mut out = upstream.clone();
    let upstream_is_img = out
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(super::image::is_image_mime);
    if !upstream_is_img {
        if let Some(ct) = saved
            .response_headers()
            .get("content-type")
            .filter(|v| v.to_str().ok().is_some_and(super::image::is_image_mime))
        {
            out.insert("content-type", ct.clone());
        }
    }
    out
}

fn artwork_cache_control(meta: &Metadata) -> String {
    match meta.remaining_ttl_secs() {
        None => "private, max-age=300".into(),
        Some(0) => "no-store".into(),
        Some(secs) => format!("private, max-age={}", secs.min(300)),
    }
}

async fn resolve_write_ticket(
    manager: &PluginManager,
    kind: CacheKind,
    owner: &str,
    make_identity: impl Fn(&str) -> Value,
    cancel: &CancellationToken,
    ticket: Option<Ticket>,
    pre_route_key: Option<&str>,
    actual_route_key: Option<&str>,
    can_write: bool,
    is_server_error: bool,
) -> Option<Ticket> {
    let same_egress = pre_route_key.is_some() && actual_route_key == pre_route_key;
    if can_write {
        if same_egress && ticket.is_some() {
            ticket
        } else {
            drop(ticket);
            let actual_rk = actual_route_key?;
            manager
                .disk_cache
                .start(kind, owner, make_identity(actual_rk), cancel)
                .await
                .ok()
                .flatten()
        }
    } else {
        if same_egress && !is_server_error {
            if let Some(ticket) = ticket {
                ticket.finish(None).await;
            }
        } else {
            drop(ticket);
        }
        None
    }
}

pub(super) enum CandidateFetch {
    Hit(Response<Body>),
    Uncacheable,
    Failed(crate::repair::ImageFailureSample, Result<Response<Body>>),
}

pub(super) async fn proxy_buffered_image(
    manager: &Arc<PluginManager>,
    session: &Session,
    resource: &Resource,
    route: &crate::proxy::Route,
    kind: CacheKind,
) -> Result<CandidateFetch> {
    let (network, revision) = &session.providers[&resource.provider];
    let headers = network::headers(&resource.headers)?;
    let allow_passive_cookies = manager.is_public_artwork_provider(&resource.provider).await;
    let Some(target) = network.cache_target_for(&resource.url, &headers, true, allow_passive_cookies) else {
        return Ok(CandidateFetch::Uncacheable);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(CandidateFetch::Uncacheable);
    };
    if !manager.disk_cache.is_enabled(kind) {
        return Ok(CandidateFetch::Uncacheable);
    }
    route.prefer_proxy(resource.proxy_hint);
    let image_transform = (!resource.transforms["image"].is_null()).then(|| &resource.transforms["image"]);
    let make_identity = |route_key: &str| {
        let mut identity = json!([
            target.as_str(),
            resource.headers,
            scope,
            network.strict(),
            route_key
        ]);
        if let Some(tx) = image_transform {
            identity = json!(["image-transform", tx, identity]);
        }
        identity
    };
    let pre_route_key = network.cache_route_key(route, &target).await;
    let mut ticket = if let Some(route_key) = pre_route_key.as_deref() {
        manager
            .disk_cache
            .start(kind, &resource.provider, make_identity(route_key), &session.cancel)
            .await?
    } else {
        None
    };
    if session.cancel.is_cancelled() {
        return Err(PluginError::cancelled());
    }
    if network
        .cache_target_for(&resource.url, &headers, true, allow_passive_cookies)
        .is_none()
    {
        return Ok(CandidateFetch::Uncacheable);
    }
    let old = ticket.as_mut().and_then(|t| t.entry.take());
    if old.as_ref().is_some_and(|entry| entry.meta.fresh()) {
        let entry = old.unwrap();
        return Ok(CandidateFetch::Hit(cached(&entry.meta, entry.body, false, true)));
    }
    let validator = old.as_ref().and_then(|entry| entry.meta.validator());
    let send_upstream = |validator| {
        let headers = headers.clone();
        async move {
            tokio::time::timeout(
                Duration::from_secs(20),
                network.request_with_validator(
                    route,
                    &resource.url,
                    Method::GET,
                    headers,
                    None,
                    true,
                    true,
                    network::Queue::Media,
                    &session.cancel,
                    validator,
                ),
            )
            .await
        }
    };
    let map_fetch_error = |upstream_res: std::result::Result<Result<reqwest::Response>, tokio::time::error::Elapsed>| -> Result<std::result::Result<reqwest::Response, CandidateFetch>> {
        match upstream_res {
            Ok(Ok(res)) => Ok(Ok(res)),
            Ok(Err(err)) => {
                if err.code == "CANCELLED" {
                    return Err(err);
                }
                let sample = crate::repair::make_failure_sample(
                    crate::repair::ImageIssueKind::Network,
                    &resource.url,
                    None,
                    None,
                    None,
                );
                Ok(Err(CandidateFetch::Failed(sample, Err(err))))
            }
            Err(_) => {
                let sample = crate::repair::make_failure_sample(
                    crate::repair::ImageIssueKind::Network,
                    &resource.url,
                    None,
                    None,
                    None,
                );
                Ok(Err(CandidateFetch::Failed(sample, Err(PluginError::timeout()))))
            }
        }
    };
    let mut upstream = match map_fetch_error(send_upstream(validator).await)? {
        Ok(res) => res,
        Err(failed) => return Ok(failed),
    };
    let egress_path = |response: &reqwest::Response| {
        response
            .extensions()
            .get::<network::Egress>()
            .and_then(|egress| egress.path.clone())
    };
    let mut actual_route_key = egress_path(&upstream);
    let same_egress = pre_route_key.is_some() && actual_route_key == pre_route_key;
    if upstream.status() == StatusCode::NOT_MODIFIED
        && !(Network::cacheable_artwork_response(&upstream, &target, allow_passive_cookies) && same_egress)
    {
        upstream = match map_fetch_error(send_upstream(None).await)? {
            Ok(res) => res,
            Err(failed) => return Ok(failed),
        };
        actual_route_key = egress_path(&upstream);
    }
    let status = upstream.status();
    let final_url = upstream.url().to_string();
    let same_egress = pre_route_key.is_some() && actual_route_key == pre_route_key;
    let is_cacheable = Network::cacheable_artwork_response(&upstream, &target, allow_passive_cookies);
    let allowed = is_cacheable && actual_route_key.is_some();
    let public_only = target.query().is_some() || upstream.url().query().is_some();
    let freshness = |headers: &HeaderMap, previous: Option<&Metadata>| {
        Metadata::refreshed_artwork(headers, previous, public_only, allow_passive_cookies)
    };
    if status == StatusCode::NOT_MODIFIED && is_cacheable && same_egress {
        if let (Some(entry), Some(ticket)) = (old, ticket.take()) {
            let refreshed_headers = preserved_304_headers(upstream.headers(), &entry.meta);
            let meta = freshness(&refreshed_headers, Some(&entry.meta));
            let response = cached(meta.as_ref().unwrap_or(&entry.meta), entry.body.clone(), false, true);
            ticket
                .finish(meta.map(|meta| Entry {
                    meta,
                    body: entry.body,
                }))
                .await;
            return Ok(CandidateFetch::Hit(response));
        }
    }
    let upstream_ct = upstream
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if !status.is_success() {
        resolve_write_ticket(
            manager,
            kind,
            &resource.provider,
            make_identity,
            &session.cancel,
            ticket,
            pre_route_key.as_deref(),
            actual_route_key.as_deref(),
            false,
            status.is_server_error(),
        )
        .await;
        let sample = crate::repair::make_failure_sample(
            super::issue_kind_for_status(status),
            &final_url,
            Some(status.as_u16()),
            (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
            None,
        );
        return Ok(CandidateFetch::Failed(
            sample,
            Ok(Response::builder().status(status).body(Body::empty()).unwrap()),
        ));
    }
    let data = super::read_upstream(&mut upstream, &session.cancel, MAX_RESOURCE).await?;
    let (plain, norm_ct) = if let Some(tx) = image_transform.filter(|t| t["type"] == "aes-cbc") {
        let head = data[..data.len().min(16)].to_vec();
        match super::image::decrypt_aes_cbc_image(tx, &upstream_ct, data) {
            Ok((plain, norm_ct, _)) => (plain, norm_ct),
            Err(err) => {
                resolve_write_ticket(
                    manager,
                    kind,
                    &resource.provider,
                    make_identity,
                    &session.cancel,
                    ticket,
                    pre_route_key.as_deref(),
                    actual_route_key.as_deref(),
                    false,
                    false,
                )
                .await;
                let sample = crate::repair::make_failure_sample(
                    crate::repair::ImageIssueKind::DecryptFailed,
                    &final_url,
                    Some(status.as_u16()),
                    (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                    Some(&head),
                );
                return Ok(CandidateFetch::Failed(
                    sample,
                    Err(PluginError::new("UNSUPPORTED", err.message)),
                ));
            }
        }
    } else if super::image::is_valid_fallback_candidate(&upstream_ct, &data) {
        let ct = if super::image::is_image_mime(&upstream_ct) {
            upstream_ct.clone()
        } else {
            super::image::sniff_image_mime(&data)
                .unwrap_or(&upstream_ct)
                .to_owned()
        };
        (data, ct)
    } else {
        resolve_write_ticket(
            manager,
            kind,
            &resource.provider,
            make_identity,
            &session.cancel,
            ticket,
            pre_route_key.as_deref(),
            actual_route_key.as_deref(),
            false,
            false,
        )
        .await;
        let issue = super::image::classify_non_image(&upstream_ct, &data)
            .unwrap_or(crate::repair::ImageIssueKind::EncryptedOrNonImage);
        let sample = crate::repair::make_failure_sample(
            issue,
            &final_url,
            Some(status.as_u16()),
            (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
            Some(&data),
        );
        return Ok(CandidateFetch::Failed(
            sample,
            Err(PluginError::new("UNSUPPORTED", "候选图片返回非图片数据")),
        ));
    };
    let mut cache_headers = upstream.headers().clone();
    if let Ok(value) = HeaderValue::from_str(&norm_ct) {
        cache_headers.insert("content-type", value);
    }
    let entry = (allowed && status == StatusCode::OK && plain.len() <= MAX_RESOURCE)
        .then(|| freshness(&cache_headers, None))
        .flatten()
        .map(|meta| Entry {
            meta,
            body: plain.clone(),
        });
    let cache_control = entry.as_ref().map(|e| artwork_cache_control(&e.meta));
    let write_ticket = resolve_write_ticket(
        manager,
        kind,
        &resource.provider,
        make_identity,
        &session.cancel,
        ticket,
        pre_route_key.as_deref(),
        actual_route_key.as_deref(),
        entry.is_some(),
        false,
    )
    .await;
    if let Some(write_ticket) = write_ticket {
        write_ticket.finish(entry).await;
    }
    let mut response = super::bounded_response(plain, &norm_ct, Method::GET, &HeaderMap::new())?;
    if let Some(cc) = cache_control.and_then(|v| HeaderValue::from_str(&v).ok()) {
        response.headers_mut().insert("cache-control", cc);
    }
    Ok(CandidateFetch::Hit(response))
}

pub(super) async fn proxy(
    manager: &PluginManager,
    session: &Session,
    resource: &Resource,
    route: &crate::proxy::Route,
    kind: CacheKind,
) -> Result<Option<Response<Body>>> {
    let (network, revision) = &session.providers[&resource.provider];
    let headers = network::headers(&resource.headers)?;
    let artwork = kind == CacheKind::Images;
    let subtitle = resource.subtitle_format.as_deref();
    let image_transform = (artwork && !resource.transforms["image"].is_null())
        .then(|| &resource.transforms["image"]);
    let allow_passive_cookies =
        artwork && manager.is_public_artwork_provider(&resource.provider).await;
    let Some(target) =
        network.cache_target_for(&resource.url, &headers, artwork, allow_passive_cookies)
    else {
        return Ok(None);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(None);
    };
    if !manager.disk_cache.is_enabled(kind) {
        return Ok(None);
    }
    route.prefer_proxy(resource.proxy_hint);
    let make_identity = |route_key: &str| {
        let mut identity = json!([
            target.as_str(),
            resource.headers,
            scope,
            network.strict(),
            route_key
        ]);
        if let Some(format) = subtitle {
            identity = json!(["subtitle", format, identity]);
        }
        if let Some(tx) = image_transform {
            identity = json!(["image-transform", tx, identity]);
        }
        identity
    };
    let pre_route_key = network.cache_route_key(route, &target).await;
    let mut ticket = if let Some(route_key) = pre_route_key.as_deref() {
        manager
            .disk_cache
            .start(kind, &resource.provider, make_identity(route_key), &session.cancel)
            .await?
    } else {
        None
    };
    if session.cancel.is_cancelled() {
        return Err(PluginError::cancelled());
    }
    if network
        .cache_target_for(&resource.url, &headers, artwork, allow_passive_cookies)
        .is_none()
    {
        return Ok(None);
    }
    let old = ticket.as_mut().and_then(|t| t.entry.take());
    if old.as_ref().is_some_and(|entry| entry.meta.fresh()) {
        let entry = old.unwrap();
        if artwork {
            manager.image_diagnostics.record_ok(&resource.provider);
        }
        let route_key = pre_route_key.unwrap();
        let via_proxy = route_key != "direct";
        let mut response = cached(
            &entry.meta,
            entry.body,
            subtitle == Some("srt"),
            artwork,
        );
        response.extensions_mut().insert(network::Egress {
            path: Some(route_key),
            via_proxy,
        });
        return Ok(Some(response));
    }
    let validator = old.as_ref().and_then(|entry| entry.meta.validator());
    let send_upstream = |validator| {
        let headers = headers.clone();
        async move {
            tokio::time::timeout(
                Duration::from_secs(20),
                network.request_with_validator(
                    route,
                    &resource.url,
                    Method::GET,
                    headers,
                    None,
                    true,
                    true,
                    network::Queue::Media,
                    &session.cancel,
                    validator,
                ),
            )
            .await
        }
    };
    let map_disk_error = |upstream_res: std::result::Result<Result<reqwest::Response>, tokio::time::error::Elapsed>| -> Result<reqwest::Response> {
        match upstream_res {
            Ok(Ok(res)) => Ok(res),
            Ok(Err(err)) => {
                if artwork && err.code != "CANCELLED" {
                    manager.image_diagnostics.record_failure(
                        &resource.provider,
                        crate::repair::make_failure_sample(
                            crate::repair::ImageIssueKind::Network,
                            &resource.url,
                            None,
                            None,
                            None,
                        ),
                    );
                }
                Err(err)
            }
            Err(_) => {
                if artwork {
                    manager.image_diagnostics.record_failure(
                        &resource.provider,
                        crate::repair::make_failure_sample(
                            crate::repair::ImageIssueKind::Network,
                            &resource.url,
                            None,
                            None,
                            None,
                        ),
                    );
                }
                Err(PluginError::timeout())
            }
        }
    };
    let mut upstream = map_disk_error(send_upstream(validator).await)?;
    let mut egress = upstream.extensions().get::<network::Egress>().cloned();
    super::check_session_egress(
        session,
        resource,
        route,
        upstream.url(),
        upstream.status(),
        egress.as_ref(),
    )?;
    let mut actual_route_key = egress.as_ref().and_then(|e| e.path.clone());
    let is_cacheable = |response: &reqwest::Response| {
        if artwork {
            Network::cacheable_artwork_response(response, &target, allow_passive_cookies)
        } else {
            Network::cacheable_response(response, &target)
        }
    };
    let same_egress = pre_route_key.is_some() && actual_route_key == pre_route_key;
    if upstream.status() == StatusCode::NOT_MODIFIED && !(is_cacheable(&upstream) && same_egress) {
        upstream = map_disk_error(send_upstream(None).await)?;
        egress = upstream.extensions().get::<network::Egress>().cloned();
        actual_route_key = egress.as_ref().and_then(|e| e.path.clone());
        super::check_session_egress(
            session,
            resource,
            route,
            upstream.url(),
            upstream.status(),
            egress.as_ref(),
        )?;
    }
    let status = upstream.status();
    let same_egress = pre_route_key.is_some() && actual_route_key == pre_route_key;
    let cacheable = is_cacheable(&upstream);
    let allowed = cacheable && actual_route_key.is_some();
    let public_only = target.query().is_some() || upstream.url().query().is_some();
    let freshness = |headers: &HeaderMap, previous: Option<&Metadata>| {
        if artwork {
            Metadata::refreshed_artwork(headers, previous, public_only, allow_passive_cookies)
        } else if target.query().is_some() {
            Metadata::with_ttl(headers, previous, u64::MAX, u64::MAX, true)
        } else {
            Metadata::refreshed(headers, previous, kind)
        }
    };
    if status == StatusCode::NOT_MODIFIED && cacheable && same_egress {
        if let (Some(entry), Some(ticket)) = (old, ticket.take()) {
            if artwork {
                manager.image_diagnostics.record_ok(&resource.provider);
            }
            let refreshed_headers = if artwork {
                Some(preserved_304_headers(upstream.headers(), &entry.meta))
            } else {
                None
            };
            let meta = freshness(
                refreshed_headers.as_ref().unwrap_or(upstream.headers()),
                Some(&entry.meta),
            );
            let mut response = cached(
                meta.as_ref().unwrap_or(&entry.meta),
                entry.body.clone(),
                subtitle == Some("srt"),
                artwork,
            );
            response.extensions_mut().insert(network::Egress {
                path: pre_route_key,
                via_proxy: egress.is_some_and(|e| e.via_proxy),
            });
            ticket
                .finish(meta.map(|meta| Entry {
                    meta,
                    body: entry.body,
                }))
                .await;
            return Ok(Some(response));
        }
    }
    if subtitle == Some("srt") {
        if !status.is_success() {
            resolve_write_ticket(
                manager,
                kind,
                &resource.provider,
                make_identity,
                &session.cancel,
                ticket,
                pre_route_key.as_deref(),
                actual_route_key.as_deref(),
                false,
                status.is_server_error(),
            )
            .await;
            return Ok(Some(
                Response::builder()
                    .status(status)
                    .body(Body::empty())
                    .unwrap(),
            ));
        }
        let content_type = upstream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let data = super::read_upstream(&mut upstream, &session.cancel, MAX_RESOURCE).await?;
        let bytes = subtitles::srt_to_vtt(&data, &content_type)?;
        let entry = (allowed && status == StatusCode::OK && bytes.len() <= MAX_RESOURCE)
            .then(|| freshness(upstream.headers(), None))
            .flatten()
            .map(|meta| Entry {
                meta,
                body: bytes.clone(),
            });
        let write_ticket = resolve_write_ticket(
            manager,
            kind,
            &resource.provider,
            make_identity,
            &session.cancel,
            ticket,
            pre_route_key.as_deref(),
            actual_route_key.as_deref(),
            entry.is_some(),
            false,
        )
        .await;
        if let Some(write_ticket) = write_ticket {
            write_ticket.finish(entry).await;
        }
        return super::bounded_response(
            bytes,
            "text/vtt; charset=utf-8",
            Method::GET,
            &HeaderMap::new(),
        )
        .map(Some);
    }
    if let Some(tx) = image_transform.filter(|t| t["type"] == "aes-cbc") {
        if !status.is_success() {
            let ct = upstream
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok());
            manager.image_diagnostics.record_failure(
                &resource.provider,
                crate::repair::make_failure_sample(
                    super::issue_kind_for_status(status),
                    upstream.url().as_str(),
                    Some(status.as_u16()),
                    ct,
                    None,
                ),
            );
            resolve_write_ticket(
                manager,
                kind,
                &resource.provider,
                make_identity,
                &session.cancel,
                ticket,
                pre_route_key.as_deref(),
                actual_route_key.as_deref(),
                false,
                status.is_server_error(),
            )
            .await;
            return Ok(Some(
                Response::builder()
                    .status(status)
                    .body(Body::empty())
                    .unwrap(),
            ));
        }
        let upstream_ct = upstream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let data = super::read_upstream(&mut upstream, &session.cancel, MAX_RESOURCE).await?;
        let head = data[..data.len().min(16)].to_vec();
        let (plain, norm_ct, _) = match super::image::decrypt_aes_cbc_image(tx, &upstream_ct, data) {
            Ok(ok) => ok,
            Err(err) => {
                resolve_write_ticket(
                    manager,
                    kind,
                    &resource.provider,
                    make_identity,
                    &session.cancel,
                    ticket,
                    pre_route_key.as_deref(),
                    actual_route_key.as_deref(),
                    false,
                    false,
                )
                .await;
                manager.image_diagnostics.record_failure(
                    &resource.provider,
                    crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::DecryptFailed,
                        upstream.url().as_str(),
                        Some(status.as_u16()),
                        Some(&upstream_ct),
                        Some(&head),
                    ),
                );
                return Err(err);
            }
        };
        manager.image_diagnostics.record_ok(&resource.provider);
        let mut cache_headers = upstream.headers().clone();
        if let Ok(value) = HeaderValue::from_str(&norm_ct) {
            cache_headers.insert("content-type", value);
        }
        let entry = (allowed && status == StatusCode::OK && plain.len() <= MAX_RESOURCE)
            .then(|| freshness(&cache_headers, None))
            .flatten()
            .map(|meta| Entry {
                meta,
                body: plain.clone(),
            });
        let cache_control = entry.as_ref().map(|e| artwork_cache_control(&e.meta));
        let write_ticket = resolve_write_ticket(
            manager,
            kind,
            &resource.provider,
            make_identity,
            &session.cancel,
            ticket,
            pre_route_key.as_deref(),
            actual_route_key.as_deref(),
            entry.is_some(),
            false,
        )
        .await;
        if let Some(write_ticket) = write_ticket {
            write_ticket.finish(entry).await;
        }
        let mut response = super::bounded_response(plain, &norm_ct, Method::GET, &HeaderMap::new())?;
        if let Some(cc) = cache_control.and_then(|v| HeaderValue::from_str(&v).ok()) {
            response.headers_mut().insert("cache-control", cc);
        }
        return Ok(Some(response));
    }
    let total_content_length = upstream
        .content_length()
        .or_else(|| {
            upstream
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
        });
    let mut effective_headers = upstream.headers().clone();
    let mut pending_first = None;
    let is_image = if artwork {
        let upstream_ct = upstream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        if !status.is_success() {
            manager.image_diagnostics.record_failure(
                &resource.provider,
                crate::repair::make_failure_sample(
                    super::issue_kind_for_status(status),
                    upstream.url().as_str(),
                    Some(status.as_u16()),
                    (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                    None,
                ),
            );
            false
        } else {
            pending_first = super::read_first_non_empty_chunk(&mut upstream, &session.cancel).await?;
            let sniffed = pending_first
                .as_deref()
                .and_then(super::image::sniff_image_mime);
            if let Some(mime) = sniffed.filter(|_| !super::image::is_image_mime(&upstream_ct)) {
                if let Ok(value) = HeaderValue::from_str(mime) {
                    effective_headers.insert("content-type", value);
                }
                manager.image_diagnostics.record_ok(&resource.provider);
                true
            } else if let Some(bytes) = pending_first.as_deref() {
                if let Some(kind) = super::image::classify_non_image(&upstream_ct, bytes) {
                    manager.image_diagnostics.record_failure(
                        &resource.provider,
                        crate::repair::make_failure_sample(
                            kind,
                            upstream.url().as_str(),
                            Some(status.as_u16()),
                            (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                            Some(bytes),
                        ),
                    );
                    false
                } else {
                    manager.image_diagnostics.record_ok(&resource.provider);
                    super::image::is_image_mime(&upstream_ct) || sniffed.is_some()
                }
            } else {
                manager.image_diagnostics.record_failure(
                    &resource.provider,
                    crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::EncryptedOrNonImage,
                        upstream.url().as_str(),
                        Some(status.as_u16()),
                        (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                        None,
                    ),
                );
                false
            }
        }
    } else {
        upstream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("image/"))
    };
    let mut response = response_builder_from(status, &effective_headers);
    if let Some(egress) = egress {
        response = response.extension(egress);
    }
    let meta = (allowed
        && status == StatusCode::OK
        && (!artwork || is_image)
        && total_content_length.is_none_or(|size| size <= MAX_RESOURCE as u64))
    .then(|| freshness(&effective_headers, None))
    .flatten();
    if artwork {
        if let (Some(cc), Some(headers)) = (
            meta.as_ref()
                .map(artwork_cache_control)
                .and_then(|v| HeaderValue::from_str(&v).ok()),
            response.headers_mut(),
        ) {
            headers.insert("cache-control", cc);
        }
    }
    let write_ticket = resolve_write_ticket(
        manager,
        kind,
        &resource.provider,
        make_identity,
        &session.cancel,
        ticket,
        pre_route_key.as_deref(),
        actual_route_key.as_deref(),
        meta.is_some(),
        status.is_server_error(),
    )
    .await;
    let stream = response_body(
        upstream,
        write_ticket,
        meta,
        None,
        total_content_length.map(|len| len as usize),
        pending_first,
        session.cancel.clone(),
        manager.debug_logger_clone(),
        format!("kind={} provider={}", resource.kind, resource.provider),
    )
    .await;
    Ok(Some(response.body(stream).unwrap()))
}

async fn response_body(
    upstream: reqwest::Response,
    ticket: Option<Ticket>,
    meta: Option<Metadata>,
    prefix: Option<usize>,
    content_length: Option<usize>,
    pending_first: Option<axum::body::Bytes>,
    cancel: CancellationToken,
    logger: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    log_context: String,
) -> Body {
    if let (Some(ticket), Some(meta)) = (ticket, meta) {
        let length = prefix.or(content_length);
        let capture = Capture {
            upstream,
            length,
            entry: Some(Entry {
                meta,
                body: Vec::new(),
            }),
            ticket: Some(ticket),
            pending_first,
            cancel,
            logger,
            log_context,
        };
        Body::from_stream(futures_util::stream::try_unfold(capture, move |mut capture| async move {
            let chunk = if let Some(first) = capture.pending_first.take() {
                Some(first)
            } else {
                match super::next_upstream_chunk(
                    &mut capture.upstream,
                    &capture.cancel,
                    super::STREAM_CHUNK_TIMEOUT,
                )
                .await
                {
                    Ok(chunk) => chunk,
                    Err(err) if err.code == "CANCELLED" => return Ok(None),
                    Err(err) => {
                        if let Some(logger) = &capture.logger {
                            logger(&format!(
                                "[media:stream-err] {} code={}",
                                capture.log_context, err.code
                            ));
                        }
                        return Err(err);
                    }
                }
            };
            let Some(chunk) = chunk else {
                if let Some(ticket) = capture.ticket {
                    ticket
                        .finish(capture.entry.filter(|_| prefix.is_none()))
                        .await;
                }
                return Ok::<_, PluginError>(None);
            };
            if let Some(entry) = capture.entry.as_mut() {
                let length = prefix.map_or(chunk.len(), |limit| {
                    chunk.len().min(limit - entry.body.len())
                });
                if length <= MAX_RESOURCE - entry.body.len() {
                    entry.body.extend_from_slice(&chunk[..length]);
                    if Some(entry.body.len()) == capture.length {
                        capture
                            .ticket
                            .take()
                            .unwrap()
                            .finish(capture.entry.take())
                            .await;
                    }
                } else {
                    capture.entry = None;
                }
            }
            Ok(Some((chunk, capture)))
        }))
    } else {
        super::timed_upstream_body(
            upstream,
            pending_first,
            cancel,
            super::STREAM_CHUNK_TIMEOUT,
            None,
            logger,
            log_context,
        )
    }
}

pub(super) async fn progressive(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource: &Resource,
    route: &crate::proxy::Route,
    incoming: &HeaderMap,
) -> Result<Option<Response<Body>>> {
    if incoming
        .get("range")
        .is_none_or(|value| !value.as_bytes().starts_with(b"bytes=0-"))
    {
        return Ok(None);
    }
    let (network, revision) = &session.providers[&resource.provider];
    let headers = network::headers(&resource.headers)?;
    let Some(target) = network.cache_target(&resource.url, &headers) else {
        return Ok(None);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(None);
    };
    if !manager.disk_cache.is_enabled(CacheKind::Video) {
        return Ok(None);
    }
    route.prefer_proxy(resource.proxy_hint);
    let make_identity = |route_key: &str| {
        json!([
            "mp4-prefix",
            target.as_str(),
            resource.headers,
            scope,
            network.strict(),
            route_key
        ])
    };
    let pre_route_key = network.cache_route_key(route, &target).await;
    let mut ticket = if let Some(route_key) = pre_route_key.as_deref() {
        manager
            .disk_cache
            .start(
                CacheKind::Video,
                &resource.provider,
                make_identity(route_key),
                &session.cancel,
            )
            .await?
    } else {
        None
    };
    if session.cancel.is_cancelled() {
        return Err(PluginError::cancelled());
    }
    if network.cache_target(&resource.url, &headers).is_none() {
        return Ok(None);
    }
    let request = |method, headers, validator| async {
        tokio::time::timeout(
            Duration::from_secs(20),
            network.request_with_validator(
                route,
                &resource.url,
                method,
                headers,
                None,
                true,
                true,
                network::Queue::Media,
                &session.cancel,
                validator,
            ),
        )
        .await
        .map_err(|_| PluginError::timeout())?
    };
    if let (Some(route_key), Some(entry)) = (
        pre_route_key.as_deref(),
        ticket.as_mut().and_then(|t| t.entry.take()),
    ) {
        let saved = entry.meta.response_headers();
        if let Some((0, end, total)) = parsed_range(&saved) {
            if end + 1 == entry.body.len() as u64 {
                let needs_validation = session.version > 1 || !entry.meta.fresh();
                let updated = if !needs_validation {
                    Some(entry.meta.clone())
                } else if let Some(validator) = entry.meta.validator() {
                    let mut check = headers.clone();
                    check.insert("cache-control", "no-cache".parse().unwrap());
                    match request(Method::HEAD, check, Some(validator)).await {
                        Ok(response)
                            if response.status() == StatusCode::NOT_MODIFIED
                                && Network::cacheable_response(&response, &target)
                                && response
                                    .extensions()
                                    .get::<network::Egress>()
                                    .and_then(|egress| egress.path.as_deref())
                                    == Some(route_key) =>
                        {
                            Metadata::refreshed(
                                response.headers(),
                                Some(&entry.meta),
                                CacheKind::Video,
                            )
                        }
                        Err(error) if error.code == "CANCELLED" => return Err(error),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(meta) = updated {
                    let data = axum::body::Bytes::from(entry.body);
                    if let Some(mut response) = preload::serve_cached_range(
                        manager,
                        session,
                        id,
                        resource,
                        route,
                        &Method::GET,
                        incoming,
                        &meta.response_headers(),
                        data.clone(),
                        0,
                        total,
                    )
                    .await?
                    {
                        if needs_validation {
                            if let Some(ticket) = ticket.take() {
                                ticket
                                    .finish(Some(Entry {
                                        meta,
                                        body: data.to_vec(),
                                    }))
                                    .await;
                            }
                        }
                        let via_proxy = route_key != "direct";
                        response
                            .headers_mut()
                            .insert("cache-control", "no-store".parse().unwrap());
                        response.extensions_mut().insert(network::Egress {
                            path: Some(route_key.to_owned()),
                            via_proxy,
                        });
                        return Ok(Some(response));
                    }
                }
            }
        }
    }

    let mut headers = headers;
    headers.insert("range", incoming["range"].clone());
    let upstream = request(Method::GET, headers, None).await?;
    let egress = upstream.extensions().get::<network::Egress>().cloned();
    super::check_session_egress(
        session,
        resource,
        route,
        upstream.url(),
        upstream.status(),
        egress.as_ref(),
    )?;
    let actual_route_key = egress.as_ref().and_then(|e| e.path.clone());
    let prefix = if upstream.status() == StatusCode::PARTIAL_CONTENT
        && Network::cacheable_response(&upstream, &target)
        && actual_route_key.is_some()
        && upstream
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(';').next() == Some("video/mp4"))
        && upstream
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|etag| etag.len() >= 2 && etag.starts_with('"') && etag.ends_with('"'))
    {
        parsed_range(upstream.headers()).and_then(|(start, end, total)| {
            if start != 0
                || upstream
                    .content_length()
                    .is_some_and(|size| size != end + 1)
            {
                return None;
            }
            let size = (end + 1).min(preload::PREFIX as u64) as usize;
            let mut cache_headers = upstream.headers().clone();
            cache_headers.insert(
                "content-range",
                format!("bytes 0-{}/{total}", size - 1).parse().unwrap(),
            );
            Metadata::refreshed(&cache_headers, None, CacheKind::Video).map(|meta| (meta, size))
        })
    } else {
        None
    };
    let final_url = upstream.url().clone();
    let mut response = response_builder(&upstream).extension(final_url);
    if let Some(egress) = egress {
        response = response.extension(egress);
    }
    let (meta, size) = prefix.map_or((None, None), |(meta, size)| (Some(meta), Some(size)));
    let content_length = upstream.content_length().map(|len| len as usize);
    let write_ticket = resolve_write_ticket(
        manager,
        CacheKind::Video,
        &resource.provider,
        make_identity,
        &session.cancel,
        ticket,
        pre_route_key.as_deref(),
        actual_route_key.as_deref(),
        meta.is_some(),
        upstream.status().is_server_error(),
    )
    .await;
    let body = response_body(
        upstream,
        write_ticket,
        meta,
        size,
        content_length,
        None,
        session.cancel.clone(),
        manager.debug_logger_clone(),
        format!("session={id} kind={} provider={}", resource.kind, resource.provider),
    )
    .await;
    Ok(Some(response.body(body).unwrap()))
}

fn parsed_range(headers: &HeaderMap) -> Option<(u64, u64, u64)> {
    headers
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .and_then(preload::content_range)
}

struct Capture {
    upstream: reqwest::Response,
    length: Option<usize>,
    entry: Option<Entry>,
    ticket: Option<Ticket>,
    pending_first: Option<axum::body::Bytes>,
    cancel: CancellationToken,
    logger: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    log_context: String,
}

fn cached(meta: &Metadata, bytes: Vec<u8>, converted_subtitle: bool, artwork: bool) -> Response<Body> {
    let size = bytes.len();
    let mut response = Response::new(Body::from(bytes));
    *response.headers_mut() = meta.response_headers();
    if converted_subtitle {
        response
            .headers_mut()
            .insert("content-type", "text/vtt; charset=utf-8".parse().unwrap());
    }
    let cache_control = if artwork {
        artwork_cache_control(meta)
    } else {
        "no-store".into()
    };
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_str(&cache_control).unwrap());
    response
        .headers_mut()
        .insert("content-length", size.to_string().parse().unwrap());
    response
}
