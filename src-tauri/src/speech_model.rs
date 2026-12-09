use ring::digest::{Context, SHA256};
use serde::Serialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const MODEL_REPO: &str = "https://www.modelscope.cn/api/v1/models/adaada88/sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8/repo";
const MODEL_REVISION: &str = "5955c8562e813e3b2ea81d74d50d2d6255d35de0";
const MODEL_ARCHIVE_DIR: &str =
    "sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05";
const MODEL_ARCHIVE: &str =
    "sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-punct-int8-2026-06-05.tar.bz2";
const MODEL_ARCHIVE_BYTES: u64 = 133_895_136;
const MODEL_ARCHIVE_SHA256: &str =
    "fa5f63d618e5a01526e275a358bb7772e403f84808a4769fba52cffd8160bf74";
const DIRECTORY: &str = "remote-speech-streaming";
const STAGING: &str = "remote-speech-streaming-staging";

struct ModelFile {
    source: &'static str,
    name: &'static str,
    bytes: u64,
}

const FILES: [ModelFile; 4] = [
    ModelFile {
        source: "encoder.int8.onnx",
        name: "encoder.onnx",
        bytes: 155_278_641,
    },
    ModelFile {
        source: "decoder.onnx",
        name: "decoder.onnx",
        bytes: 11_309_084,
    },
    ModelFile {
        source: "joiner.int8.onnx",
        name: "joiner.onnx",
        bytes: 2_581_422,
    },
    ModelFile {
        source: "tokens.txt",
        name: "tokens.txt",
        bytes: 58_806,
    },
];

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Progress {
    Idle,
    Downloading { percent: u8 },
    Preparing,
    Failed { message: String },
}

static DOWNLOAD: Mutex<Progress> = Mutex::new(Progress::Idle);

fn lock_download() -> std::sync::MutexGuard<'static, Progress> {
    DOWNLOAD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheState {
    used_bytes: u64,
    busy: bool,
}

pub fn cache(storage: &Path, clear: bool) -> Result<CacheState, String> {
    let mut progress = lock_download();
    let busy = matches!(
        *progress,
        Progress::Downloading { .. } | Progress::Preparing
    );
    if clear && busy {
        return Err("模型正在下载或安装，完成后可清理".into());
    }
    let used_bytes =
        cache_files(storage, clear).map_err(|error| format!("无法处理模型缓存：{error}"))?;
    if clear {
        *progress = Progress::Idle;
    }
    Ok(CacheState { used_bytes, busy })
}

fn cache_files(storage: &Path, clear: bool) -> io::Result<u64> {
    let root = match storage.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut used = 0;
    for name in [DIRECTORY, STAGING] {
        let directory = match root.join(name).canonicalize() {
            Ok(directory)
                if directory.parent() == Some(root.as_path())
                    && directory.file_name() == Some(name.as_ref()) =>
            {
                directory
            }
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "模型目录越界")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for file in fs::read_dir(directory)? {
            let file = file?;
            let name = file.file_name();
            if !file.file_type()?.is_file()
                || name != MODEL_ARCHIVE && !FILES.iter().any(|file| name == file.name)
            {
                continue;
            }
            if clear {
                fs::remove_file(file.path())?;
            } else {
                used += file.metadata()?.len();
            }
        }
    }
    Ok(used)
}

pub fn progress() -> Progress {
    lock_download().clone()
}

pub fn start(storage: PathBuf) -> Progress {
    let mut state = lock_download();
    if matches!(*state, Progress::Downloading { .. } | Progress::Preparing) {
        return state.clone();
    }
    if complete(&storage.join(DIRECTORY)) {
        *state = Progress::Idle;
        return Progress::Idle;
    }
    *state = Progress::Downloading { percent: 0 };
    tokio::spawn(async move {
        let staging = storage.join(STAGING);
        let result = install(&storage, &staging).await;
        let cleanup = remove_directory(&staging).await;
        *lock_download() = match result.and(cleanup.map_err(|error| error.to_string())) {
            Ok(()) => Progress::Idle,
            Err(message) => Progress::Failed { message },
        };
    });
    state.clone()
}

fn complete(directory: &Path) -> bool {
    let sizes = FILES.map(|file| {
        fs::metadata(directory.join(file.name))
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|file| file.len())
    });
    sizes == FILES.map(|file| Some(file.bytes))
}

async fn remove_directory(directory: &Path) -> io::Result<()> {
    match tokio::fs::remove_dir_all(directory).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

async fn install(storage: &Path, staging: &Path) -> Result<(), String> {
    let io_error = |error: io::Error| format!("无法写入语音模型：{error}");
    remove_directory(staging).await.map_err(io_error)?;
    tokio::fs::create_dir_all(staging).await.map_err(io_error)?;
    let client = reqwest::Client::builder()
        .user_agent(concat!("free-tv/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|error| format!("无法开始模型下载：{error}"))?;
    let mut response = client
        .get(MODEL_REPO)
        .query(&[("Revision", MODEL_REVISION), ("FilePath", MODEL_ARCHIVE)])
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("无法下载语音模型：{}", error.without_url()))?;
    let archive = staging.join(MODEL_ARCHIVE);
    let mut file = tokio::fs::File::create(&archive).await.map_err(io_error)?;
    let mut digest = Context::new(&SHA256);
    let mut bytes = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("模型下载中断：{}", error.without_url()))?
    {
        bytes += chunk.len() as u64;
        if bytes > MODEL_ARCHIVE_BYTES {
            return Err("语音模型文件大小校验失败。".into());
        }
        digest.update(&chunk);
        file.write_all(&chunk).await.map_err(io_error)?;
        *lock_download() = Progress::Downloading {
            percent: (bytes * 100 / MODEL_ARCHIVE_BYTES) as u8,
        };
    }
    if bytes != MODEL_ARCHIVE_BYTES || hex_digest(digest) != MODEL_ARCHIVE_SHA256 {
        return Err("语音模型文件校验失败，请重新下载。".into());
    }
    file.flush().await.map_err(io_error)?;
    drop(file);
    *lock_download() = Progress::Preparing;
    let staged = staging.to_path_buf();
    tokio::task::spawn_blocking(move || unpack_model(&archive, &staged))
        .await
        .map_err(|error| format!("语音模型解压中断：{error}"))?
        .map_err(|error| format!("无法解压语音模型：{error}"))?;
    let destination = storage.join(DIRECTORY);
    remove_directory(&destination).await.map_err(io_error)?;
    tokio::fs::rename(staging, destination)
        .await
        .map_err(|error| format!("无法安装语音模型：{error}"))
}

fn unpack_model(archive: &Path, staging: &Path) -> io::Result<()> {
    {
        let decoder = bzip2::read::MultiBzDecoder::new(fs::File::open(archive)?);
        let mut tar = tar::Archive::new(decoder);
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?;
            let Some(file) = FILES.iter().find(|file| {
                path.parent() == Some(Path::new(MODEL_ARCHIVE_DIR))
                    && path.file_name() == Some(file.source.as_ref())
            }) else {
                continue;
            };
            if !entry.header().entry_type().is_file() || entry.size() != file.bytes {
                return Err(io::Error::new(io::ErrorKind::InvalidData, file.name));
            }
            io::copy(&mut entry, &mut fs::File::create(staging.join(file.name))?)?;
        }
    }
    if !complete(staging) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "模型文件不完整"));
    }
    fs::remove_file(archive)
}

fn hex_digest(digest: Context) -> String {
    digest
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_model_cache_preserves_remote_profile_and_unrelated_files() {
        let storage =
            std::env::temp_dir().join(format!("hghub-model-test-{}", uuid::Uuid::new_v4()));
        let models = storage.join(DIRECTORY);
        let staging = storage.join(STAGING);
        fs::create_dir_all(&models).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(models.join("tokens.txt"), b"tokens").unwrap();
        fs::write(staging.join(MODEL_ARCHIVE), b"staged").unwrap();
        fs::write(storage.join("phone-remote.json"), b"profile").unwrap();
        assert_eq!(cache_files(&storage, false).unwrap(), 12);
        assert_eq!(cache_files(&storage, true).unwrap(), 0);
        assert_eq!(cache_files(&storage, false).unwrap(), 0);
        assert!(storage.join("phone-remote.json").exists());
        fs::remove_dir_all(storage).unwrap();
    }

    #[tokio::test]
    #[ignore = "downloads the 134 MB streaming model archive"]
    async fn download_reference_model() {
        let sandbox = tempfile::tempdir().unwrap();
        let storage = sandbox.path().to_path_buf();
        assert!(matches!(
            start(storage.clone()),
            Progress::Downloading { percent: 0 }
        ));
        tokio::time::timeout(Duration::from_secs(240), async {
            loop {
                match progress() {
                    Progress::Idle => break,
                    Progress::Failed { message } => panic!("{message}"),
                    _ => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        })
        .await
        .expect("speech model download did not finish");
        assert!(complete(&storage.join(DIRECTORY)));
        assert_eq!(
            fs::read_dir(storage.join(DIRECTORY)).unwrap().count(),
            FILES.len()
        );
        assert!(!storage.join(STAGING).exists());
        assert!(matches!(start(storage), Progress::Idle));
    }
}
