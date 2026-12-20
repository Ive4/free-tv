use crate::{store, PluginError, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::SystemTime,
};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

const MIB: u64 = 1024 * 1024;
const MAX_LIMIT_MB: u64 = 102_400;
const PLUGIN_LIMIT_MB: u64 = 16;
const CONTENT_LIMIT_MB: u64 = 32;
const SUBTITLE_LIMIT_MB: u64 = 64;
const KINDS: [Kind; 5] = [Kind::Images, Kind::Video, Kind::Plugins, Kind::Content, Kind::Subtitles];

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Images,
    Video,
    Plugins,
    Content,
    Subtitles,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Video => "video",
            Self::Plugins => "plugins",
            Self::Content => "content",
            Self::Subtitles => "subtitles",
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
struct Limits {
    images: u64,
    video: u64,
}

impl Default for Limits {
    fn default() -> Self {
        if cfg!(any(
            target_os = "android",
            target_os = "ios",
            target_env = "ohos"
        )) {
            Self {
                images: 480,
                video: 512,
            }
        } else {
            Self {
                images: 992,
                video: 3072,
            }
        }
    }
}

impl Limits {
    fn limit(self, kind: Kind) -> u64 {
        match kind {
            Kind::Images => self.images,
            Kind::Video => self.video,
            Kind::Plugins => PLUGIN_LIMIT_MB,
            Kind::Content => CONTENT_LIMIT_MB,
            Kind::Subtitles => self.video.min(SUBTITLE_LIMIT_MB),
        }
    }
}

struct FileInfo {
    bytes: u64,
    used: SystemTime,
    seq: u64,
}

#[derive(Default)]
struct Bucket {
    files: HashMap<String, FileInfo>,
    bytes: u64,
    generation: u64,
    next_seq: u64,
}

impl Bucket {
    fn next_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }

    fn forget(&mut self, name: &str) {
        if let Some(file) = self.files.remove(name) {
            self.bytes -= file.bytes;
        }
    }

    fn remove(&mut self, dir: &Path, name: &str) -> Result<()> {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        self.forget(name);
        Ok(())
    }

    fn trim(&mut self, dir: &Path, bytes: u64, protect: Option<&str>) -> Result<()> {
        if self.bytes <= bytes {
            return Ok(());
        }
        let mut files: Vec<_> = self
            .files
            .iter()
            .filter(|(name, _)| Some(name.as_str()) != protect)
            .map(|(name, file)| (file.used, file.seq, name.clone()))
            .collect();
        files.sort_unstable();
        for (_, _, name) in files {
            self.remove(dir, &name)?;
            if self.bytes <= bytes {
                break;
            }
        }
        Ok(())
    }
}

struct State {
    limits: Limits,
    buckets: [Bucket; KINDS.len()],
}

pub(crate) struct DiskCache {
    config: PathBuf,
    root: PathBuf,
    state: Mutex<State>,
    pending: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}

pub(crate) fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

impl DiskCache {
    pub(crate) fn open(data: &Path, root: PathBuf) -> Result<Self> {
        let config = data.join("cache-limits.json");
        let limits: Limits = match fs::read(&config) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| PluginError::internal("缓存设置文件格式无效"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Limits::default(),
            Err(e) => return Err(e.into()),
        };
        let subtitle_migration = root.join(".subtitles-v1");
        let migrate_subtitles = !subtitle_migration.try_exists()?;
        let mut buckets: [Bucket; KINDS.len()] = Default::default();
        for kind in KINDS {
            let dir = root.join(kind.name());
            let bucket = &mut buckets[kind as usize];
            let files = match fs::read_dir(&dir) {
                Ok(files) => files,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for file in files {
                let file = file?;
                if !file.file_type()?.is_file() {
                    continue;
                }
                let name = file.file_name().to_string_lossy().into_owned();
                if name.ends_with(".tmp") {
                    fs::remove_file(file.path())?;
                } else if name.len() == 129 && name.as_bytes()[64] == b'-' {
                    if migrate_subtitles && kind == Kind::Video && is_subtitle_cache(&file.path())? {
                        let subtitles = root.join(Kind::Subtitles.name());
                        fs::create_dir_all(&subtitles)?;
                        let target = subtitles.join(&name);
                        if target.exists() {
                            fs::remove_file(file.path())?;
                        } else {
                            fs::rename(file.path(), target)?;
                        }
                        continue;
                    }
                    let meta = file.metadata()?;
                    bucket.bytes += meta.len();
                    let seq = bucket.next_seq();
                    bucket.files.insert(
                        name,
                        FileInfo {
                            bytes: meta.len(),
                            used: meta.modified()?,
                            seq,
                        },
                    );
                }
            }
            bucket.trim(&dir, limits.limit(kind).min(MAX_LIMIT_MB) * MIB, None)?;
        }
        if migrate_subtitles {
            store::atomic_write(&subtitle_migration, b"1")?;
        }
        Ok(Self {
            config,
            root,
            state: Mutex::new(State { limits, buckets }),
            pending: Default::default(),
        })
    }

    pub(crate) fn operation(&self, action: &str, params: &Value) -> Result<Value> {
        let mut state = self.state.lock().unwrap();
        match action {
            "state" => {}
            "set" | "clear" => {
                let kind = KINDS
                    .into_iter()
                    .find(|kind| params["kind"] == kind.name())
                    .ok_or_else(|| PluginError::invalid("无效的缓存类型"))?;
                let limit = if action == "set" {
                    let limit = params["limitMb"]
                        .as_u64()
                        .filter(|n| *n <= MAX_LIMIT_MB)
                        .ok_or_else(|| {
                            PluginError::invalid("缓存上限须为 0 到 102400 MB 的整数")
                        })?;
                    let mut next = state.limits;
                    match kind {
                        Kind::Images => next.images = limit,
                        Kind::Video => next.video = limit,
                        Kind::Plugins | Kind::Content | Kind::Subtitles => {
                            return Err(PluginError::invalid("该缓存额度由宿主管理"))
                        }
                    }
                    let bytes = serde_json::to_vec(&next)
                        .map_err(|_| PluginError::internal("无法编码缓存设置"))?;
                    store::atomic_write(&self.config, &bytes)?;
                    state.limits = next;
                    limit
                } else {
                    0
                };
                let bucket = &mut state.buckets[kind as usize];
                bucket.generation = bucket.generation.wrapping_add(1);
                bucket.trim(&self.root.join(kind.name()), limit * MIB, None)?;
                if action == "set" && kind == Kind::Video {
                    let limit = state.limits.limit(Kind::Subtitles) * MIB;
                    let subtitles = &mut state.buckets[Kind::Subtitles as usize];
                    subtitles.generation = subtitles.generation.wrapping_add(1);
                    subtitles.trim(&self.root.join(Kind::Subtitles.name()), limit, None)?;
                }
            }
            _ => return Err(PluginError::new("UNSUPPORTED", "未知缓存操作")),
        }
        let mut value = json!({});
        for kind in KINDS {
            value[kind.name()] = json!({ "usedBytes": state.buckets[kind as usize].bytes });
            if matches!(kind, Kind::Images | Kind::Video) {
                value[kind.name()]["limitMb"] = json!(state.limits.limit(kind));
            }
        }
        Ok(value)
    }

    pub(crate) fn is_enabled(&self, kind: Kind) -> bool {
        self.state.lock().unwrap().limits.limit(kind) > 0
    }

    pub(crate) fn remove_provider(&self, provider: &str) {
        let prefix = digest(provider);
        let mut state = self.state.lock().unwrap();
        for kind in [Kind::Images, Kind::Video, Kind::Content, Kind::Subtitles] {
            let bucket = &mut state.buckets[kind as usize];
            bucket.generation = bucket.generation.wrapping_add(1);
            let dir = self.root.join(kind.name());
            let names: Vec<_> = bucket
                .files
                .keys()
                .filter(|name| name.starts_with(&prefix))
                .cloned()
                .collect();
            for name in names {
                let _ = bucket.remove(&dir, &name);
            }
        }
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        kind: Kind,
        owner: &str,
        identity: Value,
        cancel: &CancellationToken,
    ) -> Result<Option<Ticket>> {
        if self
            .state
            .try_lock()
            .is_ok_and(|state| state.limits.limit(kind) == 0)
        {
            return Ok(None);
        }
        let name = format!("{}-{}", digest(owner), digest(&identity.to_string()));
        let key = format!("{}/{name}", kind.name());
        let lock = {
            let mut pending = self.pending.lock().unwrap();
            pending.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = pending.get(&key).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                pending.insert(key, Arc::downgrade(&lock));
                lock
            }
        };
        let guard = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            guard = lock.lock_owned() => guard,
        };
        let cache = self.clone();
        Ok(tokio::task::spawn_blocking(move || {
            let mut state = cache.state.lock().unwrap();
            if state.limits.limit(kind) == 0 {
                return None;
            }
            let bucket = &mut state.buckets[kind as usize];
            let dir = cache.root.join(kind.name());
            let seq = bucket.files.contains_key(&name).then(|| bucket.next_seq());
            let entry = if let Some(info) = bucket.files.get_mut(&name) {
                let path = dir.join(&name);
                let value = fs::read(&path)
                    .ok()
                    .and_then(|bytes| Entry::decode(bytes, kind));
                if value.is_some() {
                    info.used = SystemTime::now();
                    info.seq = seq.unwrap();
                    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
                        let _ = file.set_modified(info.used);
                    }
                } else {
                    let _ = bucket.remove(&dir, &name);
                }
                value
            } else {
                None
            };
            let generation = bucket.generation;
            drop(state);
            Some(Ticket {
                cache,
                kind,
                name,
                generation,
                entry,
                _guard: guard,
            })
        })
        .await
        .map_err(|_| PluginError::internal("读取缓存未完成"))?)
    }
}

pub(crate) struct Ticket {
    cache: Arc<DiskCache>,
    kind: Kind,
    name: String,
    generation: u64,
    pub(crate) entry: Option<Entry>,
    _guard: OwnedMutexGuard<()>,
}

impl Ticket {
    pub(crate) async fn finish(self, entry: Option<Entry>) {
        // A discarded/evicted cache entry must never affect a successful transfer.
        let _ = tokio::task::spawn_blocking(move || self.write(entry)).await;
    }

    fn write(self, entry: Option<Entry>) -> Result<()> {
        let mut state = self.cache.state.lock().unwrap();
        let limit = state.limits.limit(self.kind).min(MAX_LIMIT_MB) * MIB;
        let bucket = &mut state.buckets[self.kind as usize];
        if self.generation != bucket.generation {
            return Ok(());
        }
        let dir = self.cache.root.join(self.kind.name());
        let Some(entry) = entry else {
            return bucket.remove(&dir, &self.name);
        };
        let bytes = entry.encode(self.kind)?;
        let size = bytes.len() as u64;
        if size > limit {
            return bucket.remove(&dir, &self.name);
        }
        let old = bucket.files.get(&self.name).map_or(0, |file| file.bytes);
        bucket.trim(&dir, limit - size + old, Some(&self.name))?;
        store::atomic_write(&dir.join(&self.name), &bytes)?;
        bucket.forget(&self.name);
        bucket.bytes += size;
        let seq = bucket.next_seq();
        bucket.files.insert(
            self.name,
            FileInfo {
                bytes: size,
                used: SystemTime::now(),
                seq,
            },
        );
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Metadata {
    headers: BTreeMap<String, String>,
    fresh_until: u64,
    #[serde(default)]
    revalidate: bool,
}

pub(crate) struct Entry {
    pub(crate) meta: Metadata,
    pub(crate) body: Vec<u8>,
}

fn is_subtitle_cache(path: &Path) -> Result<bool> {
    use std::io::{BufRead, BufReader, Read};
    let mut line = Vec::new();
    BufReader::new(fs::File::open(path)?.take(32 * 1024)).read_until(b'\n', &mut line)?;
    let meta = serde_json::from_slice::<Metadata>(&line).ok();
    Ok(meta.as_ref().and_then(|meta| meta.headers.get("content-type"))
        .is_some_and(|content_type| matches!(content_type.split(';').next(), Some("text/vtt" | "text/x-ssa"))))
}

impl Entry {
    fn encode(self, kind: Kind) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(&self.meta)
            .map_err(|_| PluginError::internal("无法编码缓存标记"))?;
        bytes.push(b'\n');
        if kind == Kind::Plugins {
            use std::io::Write;
            let mut gzip = flate2::write::GzEncoder::new(bytes, flate2::Compression::fast());
            gzip.write_all(&self.body)?;
            return gzip.finish().map_err(Into::into);
        }
        bytes.extend(self.body);
        Ok(bytes)
    }

    fn decode(mut bytes: Vec<u8>, kind: Kind) -> Option<Self> {
        let split = bytes.iter().position(|byte| *byte == b'\n')?;
        let meta = serde_json::from_slice(&bytes[..split]).ok()?;
        let body = if kind == Kind::Plugins {
            use std::io::Read;
            const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
            let mut body = Vec::new();
            flate2::read::GzDecoder::new(&bytes[split + 1..])
                .take(MAX_DOCUMENT_BYTES as u64 + 1)
                .read_to_end(&mut body)
                .ok()?;
            if body.len() > MAX_DOCUMENT_BYTES {
                return None;
            }
            body
        } else {
            bytes.split_off(split + 1)
        };
        Some(Self { meta, body })
    }
}

impl Metadata {
    pub(crate) fn snapshot() -> Self {
        Self {
            headers: BTreeMap::new(),
            fresh_until: u64::MAX,
            revalidate: false,
        }
    }
    pub(crate) fn fresh(&self) -> bool {
        self.fresh_until > store::now()
    }

    pub(crate) fn validator(&self) -> Option<(&'static str, HeaderValue)> {
        [
            ("etag", "if-none-match"),
            ("last-modified", "if-modified-since"),
        ]
        .into_iter()
        .find_map(|(response, request)| {
            Some((
                request,
                HeaderValue::from_str(self.headers.get(response)?).ok()?,
            ))
        })
    }

    pub(crate) fn stale_within(&self, milliseconds: u64) -> bool {
        !self.revalidate && store::now().saturating_sub(self.fresh_until) <= milliseconds
    }

    pub(crate) fn remaining_ttl_secs(&self) -> Option<u64> {
        if self.revalidate {
            return Some(0);
        }
        if self.fresh_until == u64::MAX {
            return None;
        }
        Some(self.fresh_until.saturating_sub(store::now()) / 1000)
    }

    pub(crate) fn response_headers(&self) -> HeaderMap {
        self.headers
            .iter()
            .filter(|(key, _)| {
                matches!(
                    key.as_str(),
                    "content-type" | "content-range" | "etag" | "last-modified"
                )
            })
            .filter_map(|(key, value)| {
                Some((
                    HeaderName::from_bytes(key.as_bytes()).ok()?,
                    HeaderValue::from_str(value).ok()?,
                ))
            })
            .collect()
    }

    pub(crate) fn refreshed(
        headers: &HeaderMap,
        previous: Option<&Self>,
        kind: Kind,
    ) -> Option<Self> {
        let (fallback_ms, cap_ms) = if matches!(kind, Kind::Plugins) {
            (0, u64::MAX)
        } else {
            (u64::MAX, u64::MAX)
        };
        Self::with_ttl(headers, previous, fallback_ms, cap_ms, false)
    }

    pub(crate) fn refreshed_artwork(
        headers: &HeaderMap,
        previous: Option<&Self>,
        public_only: bool,
        allow_passive_set_cookie: bool,
    ) -> Option<Self> {
        Self::with_ttl_inner(
            headers,
            previous,
            u64::MAX,
            u64::MAX,
            public_only,
            allow_passive_set_cookie,
        )
    }

    pub(crate) fn with_ttl(
        headers: &HeaderMap,
        previous: Option<&Self>,
        fallback_ms: u64,
        cap_ms: u64,
        public_only: bool,
    ) -> Option<Self> {
        Self::with_ttl_inner(headers, previous, fallback_ms, cap_ms, public_only, false)
    }

    fn with_ttl_inner(
        headers: &HeaderMap,
        previous: Option<&Self>,
        fallback_ms: u64,
        cap_ms: u64,
        public_only: bool,
        allow_passive_set_cookie: bool,
    ) -> Option<Self> {
        if !allow_passive_set_cookie && headers.contains_key("set-cookie") {
            return None;
        }
        let mut saved = previous.map_or_else(BTreeMap::new, |meta| meta.headers.clone());
        saved.remove("age");
        saved.remove("date");
        for name in [
            "content-type",
            "content-range",
            "etag",
            "last-modified",
            "cache-control",
            "age",
            "date",
            "expires",
            "vary",
        ] {
            if headers.contains_key(name) {
                let values = headers
                    .get_all(name)
                    .iter()
                    .map(|value| value.to_str().ok())
                    .collect::<Option<Vec<_>>>()?;
                saved.insert(name.into(), values.join(","));
            }
        }
        if saved.get("vary").is_some_and(|vary| {
            vary.split(',').any(|v| {
                let value = v.trim();
                value == "*" || value.eq_ignore_ascii_case("cache-control")
            })
        }) {
            return None;
        }
        let directives: Vec<_> = saved
            .get("cache-control")
            .into_iter()
            .flat_map(|value| value.split(','))
            .map(|value| value.trim().to_ascii_lowercase())
            .collect();
        let has = |name| {
            directives
                .iter()
                .any(|value| value.split('=').next() == Some(name))
        };
        if has("no-store") || has("private") || (public_only && !has("public")) {
            return None;
        }
        let now = store::now();
        let timestamp = |name| {
            saved
                .get(name)
                .and_then(|s| httpdate::parse_http_date(s).ok())
                .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
        };
        let date = timestamp("date").unwrap_or(now / 1000);
        let age = saved
            .get("age")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0)
            .max((now / 1000).saturating_sub(date));
        let lifetime = if has("no-cache") {
            0
        } else if has("max-age") {
            directives
                .iter()
                .filter_map(|value| value.strip_prefix("max-age="))
                .map(|value| {
                    value
                        .trim_matches('"')
                        .parse::<u64>()
                        .unwrap_or(0)
                        .saturating_mul(1000)
                })
                .min()
                .unwrap_or(0)
        } else if saved.contains_key("expires") {
            timestamp("expires")
                .unwrap_or(0)
                .saturating_sub(date)
                .saturating_mul(1000)
        } else {
            fallback_ms
        };
        let remaining = lifetime
            .saturating_sub(age.saturating_mul(1000))
            .min(cap_ms);
        let meta = Self {
            headers: saved,
            fresh_until: now.saturating_add(remaining),
            revalidate: has("no-cache") || has("must-revalidate"),
        };
        (meta.fresh() || meta.validator().is_some()).then_some(meta)
    }
}
