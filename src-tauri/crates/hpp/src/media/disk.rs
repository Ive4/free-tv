use super::*;
use crate::disk_cache::{Entry, Metadata, Ticket};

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
    let Some(target) = network.cache_target_for(&resource.url, &headers, artwork) else {
        return Ok(None);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(None);
    };
    let mut identity = json!([
        target.as_str(),
        resource.headers,
        scope,
        network.strict(),
        route.cache_key()
    ]);
    if let Some(format) = subtitle {
        identity = json!(["subtitle", format, identity]);
    }
    let Some(mut ticket) = manager
        .disk_cache
        .start(kind, &resource.provider, identity, &session.cancel)
        .await?
    else {
        return Ok(None);
    };
    if session.cancel.is_cancelled() {
        return Err(PluginError::cancelled());
    }
    if network
        .cache_target_for(&resource.url, &headers, artwork)
        .is_none()
    {
        return Ok(None);
    }
    let old = ticket.entry.take();
    if old.as_ref().is_some_and(|entry| entry.meta.fresh()) {
        let entry = old.unwrap();
        return Ok(Some(cached(
            &entry.meta,
            entry.body,
            subtitle == Some("srt"),
        )));
    }
    let validator = old.as_ref().and_then(|entry| entry.meta.validator());
    let mut upstream = tokio::time::timeout(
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
    .map_err(|_| PluginError::timeout())??;
    let status = upstream.status();
    let allowed = Network::cacheable_response(&upstream, &target);
    let freshness = |headers: &HeaderMap, previous: Option<&Metadata>| {
        if target.query().is_some() {
            Metadata::with_ttl(headers, previous, 0, 86_400_000, true)
        } else {
            Metadata::refreshed(headers, previous, kind)
        }
    };
    if status == StatusCode::NOT_MODIFIED && allowed {
        if let Some(entry) = old {
            let meta = freshness(upstream.headers(), Some(&entry.meta));
            let response = cached(
                meta.as_ref().unwrap_or(&entry.meta),
                entry.body.clone(),
                subtitle == Some("srt"),
            );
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
            if !status.is_server_error() {
                ticket.finish(None).await;
            }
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
        ticket.finish(entry).await;
        return super::bounded_response(
            bytes,
            "text/vtt; charset=utf-8",
            Method::GET,
            &HeaderMap::new(),
        )
        .map(Some);
    }
    let response = response_builder(&upstream);
    let is_image = upstream
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("image/"));
    let meta = (allowed
        && status == StatusCode::OK
        && (!artwork || is_image)
        && upstream
            .content_length()
            .is_none_or(|size| size <= MAX_RESOURCE as u64))
    .then(|| freshness(upstream.headers(), None))
    .flatten();
    let stream = response_body(upstream, ticket, meta, None, session.cancel.clone()).await;
    Ok(Some(response.body(stream).unwrap()))
}

fn response_builder(upstream: &reqwest::Response) -> axum::http::response::Builder {
    let mut response = Response::builder()
        .status(upstream.status())
        .header("cache-control", "no-store");
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "etag",
        "last-modified",
    ] {
        if let Some(value) = upstream.headers().get(name) {
            response = response.header(name, value);
        }
    }
    response
}

async fn response_body(
    upstream: reqwest::Response,
    ticket: Ticket,
    meta: Option<Metadata>,
    prefix: Option<usize>,
    cancel: CancellationToken,
) -> Body {
    if let Some(meta) = meta {
        let length = prefix.or_else(|| upstream.content_length().map(|length| length as usize));
        let capture = Capture {
            upstream,
            length,
            entry: Some(Entry {
                meta,
                body: Vec::new(),
            }),
            ticket: Some(ticket),
        };
        Body::from_stream(
            futures_util::stream::try_unfold(capture, move |mut capture| async move {
                let Some(chunk) = capture.upstream.chunk().await? else {
                    if let Some(ticket) = capture.ticket {
                        ticket
                            .finish(capture.entry.filter(|_| prefix.is_none()))
                            .await;
                    }
                    return Ok::<_, reqwest::Error>(None);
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
            })
            .take_until(cancel.cancelled_owned()),
        )
    } else {
        if !upstream.status().is_server_error() {
            ticket.finish(None).await;
        }
        Body::from_stream(upstream.bytes_stream().take_until(cancel.cancelled_owned()))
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
    let identity = json!([
        "mp4-prefix",
        target.as_str(),
        resource.headers,
        scope,
        network.strict(),
        route.cache_key()
    ]);
    let Some(mut ticket) = manager
        .disk_cache
        .start(
            CacheKind::Video,
            &resource.provider,
            identity,
            &session.cancel,
        )
        .await?
    else {
        return Ok(None);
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
    if let Some(entry) = ticket.entry.take() {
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
                                && Network::cacheable_response(&response, &target) =>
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
                            ticket
                                .finish(Some(Entry {
                                    meta,
                                    body: data.to_vec(),
                                }))
                                .await;
                        }
                        response
                            .headers_mut()
                            .insert("cache-control", "no-store".parse().unwrap());
                        return Ok(Some(response));
                    }
                }
            }
        }
    }

    let mut headers = headers;
    headers.insert("range", incoming["range"].clone());
    let upstream = request(Method::GET, headers, None).await?;
    let prefix = if upstream.status() == StatusCode::PARTIAL_CONTENT
        && Network::cacheable_response(&upstream, &target)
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
    let response = response_builder(&upstream);
    let (meta, size) = prefix.map_or((None, None), |(meta, size)| (Some(meta), Some(size)));
    let body = response_body(upstream, ticket, meta, size, session.cancel.clone()).await;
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
}

fn cached(meta: &Metadata, bytes: Vec<u8>, converted_subtitle: bool) -> Response<Body> {
    let size = bytes.len();
    let mut response = Response::new(Body::from(bytes));
    *response.headers_mut() = meta.response_headers();
    if converted_subtitle {
        response
            .headers_mut()
            .insert("content-type", "text/vtt; charset=utf-8".parse().unwrap());
    }
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("content-length", size.to_string().parse().unwrap());
    response
}
