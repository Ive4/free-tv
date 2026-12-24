use crate::{network_policy, PluginError, Result};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::Serialize;
use std::{
    io::{self, Seek, SeekFrom},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use url::Url;
use wt_core::{
    CancelToken, Client, ClientConfig, Info, PeerInfo, PeerSource, Torrent, TorrentSpec,
};
use wt_discovery::tracker::DialerHook;
use wt_storage::DocumentStorageClient;

pub(crate) const METAINFO_LIMIT: usize = 4 * 1024 * 1024;
const TRANSFER_LIMIT: usize = 4;
const READ_LIMIT: usize = 1024 * 1024;
const METAINFO_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const TRACKER_LIMIT: usize = 32;

#[derive(Clone)]
pub enum TorrentInput {
    Magnet(String),
    Metainfo(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TorrentRoute {
    Direct { strict: bool, dht: bool },
    ProxyRequired,
}

#[derive(Clone)]
pub struct TorrentTransfers {
    slots: Arc<Semaphore>,
    cache_dir: PathBuf,
}

impl TorrentTransfers {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(TRANSFER_LIMIT)),
            cache_dir,
        }
    }

    pub fn active(&self) -> usize {
        TRANSFER_LIMIT - self.slots.available_permits()
    }

    pub async fn open(
        &self,
        input: TorrentInput,
        route: TorrentRoute,
        cancel: CancellationToken,
    ) -> Result<TorrentTransfer> {
        let TorrentRoute::Direct { strict, dht } = route else {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "当前代理路线无法承载 BT 传输",
            ));
        };
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| PluginError::new("RATE_LIMITED", "正在处理的 BT 任务已达上限"))?;
        let cache_dir = self.cache_dir.clone();
        let boot_cancel = cancel.clone();
        let boot = tokio::task::spawn_blocking(move || {
            let (spec, peers) = torrent_spec(input.clone(), strict)?;
            if boot_cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let tracker_dialer = tracker_dialer(strict);
            std::fs::create_dir_all(&cache_dir)?;
            let scratch = tempfile::Builder::new()
                .prefix("view-")
                .tempdir_in(&cache_dir)?;
            let storage = Arc::new(DocumentStorageClient::new(scratch.path()));
            storage.set_memory_limit(32 * 1024 * 1024);
            let client = Client::new(ClientConfig {
                no_dht: !dht,
                disable_utp: true,
                disable_webtorrent: true,
                disable_holepunch: true,
                accept_peer_connections: false,
                dial_rate: 16.0,
                established_conns_per_torrent: 32,
                half_open_conns_per_torrent: 8,
                total_half_open_conns: 8,
                http_user_agent: "FreeTV".into(),
                default_storage: storage.clone(),
                tracker_dialer: Some(tracker_dialer),
                address_filter: strict.then_some(public_endpoint),
                validate_info: Some(validate_info),
                webseed_http: Some(webseed_client(strict)?),
                ..ClientConfig::default()
            })
            .map_err(|_| PluginError::internal("无法启动 BT 传输"))?;
            let engine = Engine {
                client,
                storage,
                _slot: slot,
                _scratch: scratch,
            };
            let (torrent, _) = engine
                .client
                .add_torrent_spec(spec)
                .map_err(|_| PluginError::invalid("种子内容无效或超出播放限制"))?;
            torrent.disallow_data_download();
            torrent.disallow_data_upload();
            torrent.add_peers(peers);
            Ok::<_, PluginError>(TorrentTransfer(Arc::new(Transfer {
                torrent,
                input,
                route,
                _engine: engine,
            })))
        });
        let transfer = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            result = boot => result.map_err(|_| PluginError::internal("BT 初始化已中断"))??,
        };
        let info = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            metadata = tokio::time::timeout(METAINFO_TIMEOUT, async {
                loop {
                    if let Some(info) = transfer.0.torrent.info() {
                        break info;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }) => metadata.map_err(|_| PluginError::new("TIMEOUT", "未能取得种子信息，请检查做种和网络情况"))?,
        };
        let attach = tokio::task::spawn_blocking(move || {
            let torrent = &transfer.0.torrent;
            let storage = wt_storage::open_direct_play(
                &transfer.0._engine.storage,
                &info,
                torrent.info_hash(),
                &[],
            )
            .map_err(|_| PluginError::new("UNSUPPORTED", "当前种子无法建立播放缓存"))?;
            let weak = Arc::downgrade(&torrent.inner);
            storage.set_on_stream_evict(Some(Arc::new(move |index| {
                if let Some(inner) = weak.upgrade() {
                    let torrent = Torrent { inner };
                    if !torrent.closed() {
                        torrent.update_piece_completion(index as u32);
                    }
                }
            })));
            torrent.allow_data_download();
            Ok(transfer)
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(PluginError::cancelled()),
            result = attach => result.map_err(|_| PluginError::internal("BT 缓存初始化已中断"))?,
        }
    }
}

struct Engine {
    client: Client,
    storage: Arc<DocumentStorageClient>,
    _slot: OwnedSemaphorePermit,
    _scratch: tempfile::TempDir,
}

impl Drop for Engine {
    fn drop(&mut self) {
        let torrents = self.client.torrents();
        self.client.close();
        for torrent in torrents {
            if let Some(storage) = self.storage.get_storage(&torrent.info_hash().to_hex()) {
                let _ = wt_core::TorrentStorage::close(&*storage);
            }
        }
    }
}

struct Transfer {
    torrent: Torrent,
    input: TorrentInput,
    route: TorrentRoute,
    _engine: Engine,
}

#[derive(Clone)]
pub struct TorrentTransfer(Arc<Transfer>);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentFile {
    pub index: u32,
    pub name: String,
    pub length: u64,
}

impl TorrentTransfer {
    pub(crate) fn route(&self) -> TorrentRoute {
        self.0.route
    }
    pub(crate) fn input(&self) -> &TorrentInput {
        &self.0.input
    }

    pub(super) fn file_identity(&self, index: u32) -> String {
        let torrent = &self.0.torrent;
        match torrent.info_hash_v2() {
            Some(hash) => format!("btmh:1220{}/{index}", hash.to_hex()),
            None => format!("btih:{}/{index}", torrent.info_hash().to_hex()),
        }
    }

    pub fn files(&self) -> Vec<TorrentFile> {
        self.0
            .torrent
            .files()
            .into_iter()
            .filter_map(|file| {
                let name = file.path.rsplit(['/', '\\']).next().unwrap_or_default();
                let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
                if file.length() <= 0
                    || !matches!(
                        extension.as_str(),
                        "mp4" | "m4v" | "webm" | "mkv" | "mov" | "ts" | "avi" | "mpg" | "mpeg"
                    )
                {
                    return None;
                }
                Some(TorrentFile {
                    index: file.index() as u32,
                    name: name.into(),
                    length: file.length() as u64,
                })
            })
            .collect()
    }

    pub async fn read_range(
        &self,
        index: u32,
        start: u64,
        length: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<u8>> {
        let file = self.file(index)?;
        if length > READ_LIMIT
            || start > file.length() as u64
            || file.length() as u64 - start < length as u64
        {
            return Err(PluginError::invalid("BT 文件范围无效"));
        }
        let guard = ReaderCancel(Arc::new(AtomicBool::new(false)));
        let cancelled = guard.0.clone();
        let engine = self.clone();
        let read = tokio::task::spawn_blocking(move || {
            let _engine = engine;
            let mut reader = file.new_reader();
            reader.set_readahead(READ_LIMIT as i64);
            reader.set_cancel(CancelToken(cancelled));
            reader.seek(SeekFrom::Start(start))?;
            let mut bytes = vec![0u8; length];
            let mut read = 0;
            let deadline = Instant::now() + READ_TIMEOUT;
            while read < length {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let count = reader.read_timeout(&mut bytes[read..], Some(remaining))?;
                if count == 0 {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                }
                read += count;
            }
            Ok::<_, io::Error>(bytes)
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(PluginError::cancelled()),
            result = read => result.map_err(|_| PluginError::internal("BT 读取已中断"))?
                .map_err(|error| match error.kind() {
                    io::ErrorKind::TimedOut => PluginError::new("TIMEOUT", "等待 BT 分片超时"),
                    _ => PluginError::new("NETWORK", "无法读取 BT 文件"),
                }),
        }
    }

    pub(crate) fn file(&self, index: u32) -> Result<wt_core::File> {
        self.0
            .torrent
            .files()
            .into_iter()
            .find(|file| file.index() == index as usize)
            .ok_or_else(|| PluginError::new("NOT_FOUND", "种子没有对应文件"))
    }
}

struct ReaderCancel(Arc<AtomicBool>);

impl Drop for ReaderCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn torrent_spec(input: TorrentInput, strict: bool) -> Result<(TorrentSpec, Vec<PeerInfo>)> {
    let (mut spec, peers) = match input {
        TorrentInput::Magnet(raw) => {
            if raw.len() > 8192 || raw.chars().any(char::is_control) {
                return Err(PluginError::invalid("磁力链接无效"));
            }
            let magnet =
                wt_meta::parse_magnet(&raw).map_err(|_| PluginError::invalid("磁力链接无效"))?;
            let url = Url::parse(&raw).map_err(|_| PluginError::invalid("磁力链接无效"))?;
            let seeds = url
                .query_pairs()
                .filter(|(key, _)| key == "ws")
                .map(|(_, value)| value.into_owned())
                .collect();
            let peers = magnet
                .params
                .into_iter()
                .filter(|(key, _)| key == "x.pe")
                .filter_map(|(_, addr)| addr.parse::<SocketAddr>().ok())
                .filter(|addr| !strict || public_endpoint(*addr))
                .take(TRACKER_LIMIT)
                .map(|addr| PeerInfo {
                    id: None,
                    addr,
                    source: PeerSource::Direct,
                    supports_encryption: false,
                    pex: Default::default(),
                    trusted: false,
                })
                .collect();
            (
                TorrentSpec {
                    info_hash: magnet.info_hash,
                    info_hash_v2: magnet.info_hash_v2,
                    trackers: vec![magnet.trackers],
                    display_name: magnet.display_name,
                    web_seeds: seeds,
                    ..TorrentSpec::default()
                },
                peers,
            )
        }
        TorrentInput::Metainfo(raw) => {
            if raw.len() > METAINFO_LIMIT {
                return Err(PluginError::invalid("种子文件超过 4 MiB"));
            }
            let meta =
                wt_meta::parse_metainfo(&raw).map_err(|_| PluginError::invalid("种子文件无效"))?;
            let info = wt_meta::parse_info(&meta.info_bytes)
                .map_err(|_| PluginError::invalid("种子信息无效"))?;
            validate_info(&info).map_err(|_| PluginError::invalid("种子超出播放限制"))?;
            let v1 = info
                .has_v1()
                .then(|| wt_meta::info_hash_v1(&meta.info_bytes));
            let v2 = info
                .has_v2()
                .then(|| wt_meta::info_hash_v2(&meta.info_bytes));
            let trackers = if meta.announce_list.is_empty() {
                vec![vec![meta.announce]]
            } else {
                meta.announce_list
            };
            (
                TorrentSpec {
                    info_hash: v1,
                    info_hash_v2: v2,
                    info_bytes: Some(meta.info_bytes),
                    piece_layers: meta.piece_layers,
                    trackers,
                    web_seeds: meta.url_list,
                    dht_nodes: meta.nodes.into_iter().take(TRACKER_LIMIT).collect(),
                    ..TorrentSpec::default()
                },
                vec![],
            )
        }
    };
    let mut remaining = TRACKER_LIMIT;
    for tier in &mut spec.trackers {
        tier.retain(|address| {
            if remaining == 0 || !tracker_target(address, strict) {
                return false;
            }
            remaining -= 1;
            true
        });
    }
    spec.trackers.retain(|tier| !tier.is_empty());
    spec.web_seeds
        .retain(|address| network_policy::parse_target_with_mode(address, strict).is_ok());
    spec.web_seeds.truncate(TRACKER_LIMIT);
    Ok((spec, peers))
}

fn validate_info(info: &Info) -> wt_core::Result<()> {
    const MAX_PIECES: u64 = 250_000;
    const MAX_PIECE_LEN: i64 = 16 * 1024 * 1024;
    if (!info.has_v1() && !info.has_v2())
        || !(1..=MAX_PIECE_LEN).contains(&info.piece_length)
        || info.files.is_empty()
        || info.files.len() > 10_000
    {
        return Err(wt_core::CoreError::Other(
            "torrent dimensions exceed playback limits".into(),
        ));
    }
    let piece = info.piece_length as u64;
    let total = info.files.iter().try_fold(0u64, |sum, entry| {
        let size = u64::try_from(entry.length).ok()?;
        sum.checked_add(if info.has_v2() {
            size.div_ceil(piece)
        } else {
            size
        })
    });
    let pieces = total.map(|total| {
        if info.has_v2() {
            total
        } else {
            total.div_ceil(piece)
        }
    });
    if !pieces.is_some_and(|count| (1..=MAX_PIECES).contains(&count)) {
        return Err(wt_core::CoreError::Other(
            "torrent piece count exceeds playback limits".into(),
        ));
    }
    Ok(())
}

fn public_endpoint(addr: SocketAddr) -> bool {
    network_policy::allowed_ip(addr.ip())
}

fn tracker_target(raw: &str, strict: bool) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if matches!(url.scheme(), "http" | "https") {
        return network_policy::parse_target_with_mode(raw, strict).is_ok();
    }
    let ip = url
        .host_str()
        .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok());
    raw.len() <= 8192
        && !raw.chars().any(char::is_control)
        && matches!(url.scheme(), "udp" | "udp4" | "udp6")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && (!strict || ip.is_none_or(network_policy::allowed_ip))
}

fn tracker_dialer(strict: bool) -> DialerHook {
    Arc::new(move |_, authority| {
        Box::pin(async move {
            let target =
                network_policy::parse_target_with_mode(&format!("http://{authority}/"), strict)
                    .map_err(io::Error::other)?;
            let addresses = network_policy::resolve_target(&target, strict)
                .await
                .map_err(io::Error::other)?;
            tokio::net::TcpStream::connect(addresses.as_slice()).await
        })
    })
}

struct WebSeedDns;

impl Resolve for WebSeedDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let target =
                network_policy::parse_target_with_mode(&format!("http://{}/", name.as_str()), true)
                    .map_err(io::Error::other)?;
            let addresses = network_policy::resolve_target(&target, true)
                .await
                .map_err(io::Error::other)?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn webseed_client(strict: bool) -> Result<reqwest::Client> {
    crate::ensure_rustls_provider();
    let mut client = reqwest::Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .timeout(READ_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many web seed redirects");
            }
            let current = attempt
                .previous()
                .last()
                .expect("redirect requires a previous URL");
            if network_policy::redirect_target_with_mode(current, attempt.url().as_str(), strict)
                .is_err()
            {
                return attempt.error("web seed redirect is outside the network policy");
            }
            attempt.follow()
        }));
    if strict {
        client = client.dns_resolver(Arc::new(WebSeedDns));
    }
    client
        .build()
        .map_err(|_| PluginError::internal("无法初始化 BT HTTP 客户端"))
}

#[derive(Clone)]
pub(crate) enum LocalMedia {
    Torrent {
        transfer: TorrentTransfer,
        file: TorrentFile,
    },
    File(super::input::FileMedia),
    Archive(Arc<super::export::OfflineArchive>),
    StreamingProgressive(Arc<crate::downloads::ProgressiveHandle>),
    StreamingArchive(Arc<crate::downloads::SegmentArchiveHandle>),
}

impl LocalMedia {
    pub fn response(
        &self,
        method: axum::http::Method,
        headers: &axum::http::HeaderMap,
        cancel: CancellationToken,
        permit: OwnedSemaphorePermit,
    ) -> axum::http::Response<axum::body::Body> {
        use axum::{
            body::Body,
            http::{Response, StatusCode},
        };
        let (length, name) = match self {
            Self::Torrent { file, .. } => (file.length, &file.name),
            Self::File(file) => (file.length, &file.name),
            Self::Archive(_) | Self::StreamingProgressive(_) | Self::StreamingArchive(_) => {
                unreachable!("select an archive or streaming resource before serving")
            }
        };
        let Some((start, end, partial)) = range(headers, length) else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header("accept-ranges", "bytes")
                .header("content-range", format!("bytes */{length}"))
                .body(Body::empty())
                .unwrap();
        };
        let mut response = Response::builder()
            .status(if partial {
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            })
            .header("accept-ranges", "bytes")
            .header("content-length", end - start + 1)
            .header("content-type", match self {
                Self::File(file) => file.mime.as_deref().unwrap_or_else(|| content_type(name)),
                _ => content_type(name),
            });
        if partial {
            response = response.header("content-range", format!("bytes {start}-{end}/{length}"));
        }
        let body = if method == axum::http::Method::HEAD {
            Body::empty()
        } else {
            let reader = self.clone();
            let chunks = futures_util::stream::try_unfold(
                (start, reader, permit, cancel),
                move |(offset, reader, permit, cancel)| async move {
                    if offset > end {
                        return Ok::<_, io::Error>(None);
                    }
                    let size = (end - offset + 1).min(256 * 1024) as usize;
                    let bytes = match &reader {
                        Self::Torrent { transfer, file } => transfer
                            .read_range(file.index, offset, size, cancel.clone())
                            .await
                            .map_err(|error| io::Error::other(error.message))?,
                        Self::File(file) => file.read(offset, size, cancel.clone()).await?,
                        Self::Archive(_) | Self::StreamingProgressive(_) | Self::StreamingArchive(_) => {
                            unreachable!("archive or streaming requests use their dedicated handlers")
                        }
                    };
                    Ok(Some((
                        axum::body::Bytes::from(bytes),
                        (offset + size as u64, reader, permit, cancel),
                    )))
                },
            );
            Body::from_stream(chunks)
        };
        response.body(body).unwrap()
    }
}

pub(crate) fn range(headers: &axum::http::HeaderMap, length: u64) -> Option<(u64, u64, bool)> {
    let end = length - 1;
    let Some(value) = headers
        .get("range")
        .filter(|_| !headers.contains_key("if-range"))
    else {
        return Some((0, end, false));
    };
    let (first, last) = value
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?
        .split_once('-')?;
    if first.is_empty() {
        let count = last.parse::<u64>().ok()?;
        return (count > 0).then_some((length.saturating_sub(count), end, true));
    }
    let start = first.parse::<u64>().ok()?;
    let stop = if last.is_empty() {
        end
    } else {
        last.parse::<u64>().ok()?.min(end)
    };
    (start <= stop).then_some((start, stop, true))
}

pub(crate) fn content_type(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "ts" => "video/mp2t",
        "avi" => "video/x-msvideo",
        "mpeg" | "mpg" => "video/mpeg",
        _ => "application/octet-stream",
    }
}
