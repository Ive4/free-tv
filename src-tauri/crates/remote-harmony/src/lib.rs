use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hghub_remote_core::phone_remote::{Device, PhoneCommand, PhonePlatform, PhoneRemote, Signature};
use hghub_hpp::{network_policy, proxy, PluginManager};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    ffi::{c_char, c_void, CString},
    path::PathBuf,
    slice,
    sync::{Arc, LazyLock, OnceLock},
};
use tokio::runtime::{Builder, Runtime};

static REMOTE: LazyLock<PhoneRemote> = LazyLock::new(PhoneRemote::default);
static RUNTIME: OnceLock<Result<Runtime, std::io::Error>> = OnceLock::new();
static HOST: tokio::sync::OnceCell<Arc<PluginManager>> = tokio::sync::OnceCell::const_new();
static SETTINGS: OnceLock<()> = OnceLock::new();

extern "C" {
    fn hghub_huks_sign(
        payload: *const u8,
        payload_size: u32,
        key: *mut u8,
        key_size: *mut u32,
        signature: *mut u8,
        signature_size: *mut u32,
    ) -> i32;
}

#[derive(Deserialize)]
struct HarmonyPlatform {
    storage: PathBuf,
    name: String,
    discovery: Result<Vec<Device>, String>,
}

impl PhonePlatform for HarmonyPlatform {
    async fn export_plugins(&self, ids: Vec<String>) -> Result<Value, String> {
        let manager = self.plugin_manager().await.map_err(|error| error.message)?;
        let files = manager.export_plugin_files(&ids).await.map_err(|error| error.message)?;
        Ok(json!(files))
    }

    async fn storage(&self) -> Result<PathBuf, String> {
        Ok(self.storage.clone())
    }

    async fn device_name(&self) -> Result<String, String> {
        Ok(self.name.clone())
    }

    async fn discover(&self) -> Result<Vec<Device>, String> {
        self.discovery.clone()
    }

    fn sign(&self, payload: String) -> Result<Signature, String> {
        let payload = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| "配对签名数据格式无效。")?;
        let mut key = [0u8; 128];
        let mut signature = [0u8; 128];
        let mut key_size = key.len() as u32;
        let mut signature_size = signature.len() as u32;
        // The HUKS shim writes to the two caller-owned buffers up to their supplied lengths.
        let status = unsafe {
            hghub_huks_sign(
                payload.as_ptr(),
                payload.len() as u32,
                key.as_mut_ptr(),
                &mut key_size,
                signature.as_mut_ptr(),
                &mut signature_size,
            )
        };
        if status != 0 {
            return Err(format!("鸿蒙密钥服务签名失败（{status}）。"));
        }

        // X.509 SubjectPublicKeyInfo has a fixed prefix for an uncompressed P-256 key.
        const P256_SPKI: &[u8] = b"\x30\x59\x30\x13\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07\x03\x42\x00";
        let point = key
            .get(..key_size as usize)
            .and_then(|der| der.strip_prefix(P256_SPKI))
            .filter(|point| point.len() == 65 && point[0] == 4)
            .ok_or("鸿蒙密钥服务返回了不支持的公钥格式。")?;
        let signature = signature
            .get(..signature_size as usize)
            .filter(|der| der.first() == Some(&0x30) && der.len() <= 72)
            .ok_or("鸿蒙密钥服务返回了不支持的签名格式。")?;
        Ok(Signature {
            public_key: URL_SAFE_NO_PAD.encode(point),
            signature: URL_SAFE_NO_PAD.encode(signature),
        })
    }
}

impl HarmonyPlatform {
    async fn plugin_manager(&self) -> hghub_hpp::Result<&Arc<PluginManager>> {
        HOST.get_or_try_init(|| async {
            let root = self.storage.join("hpp");
            tokio::task::spawn_blocking(move || PluginManager::open(root).map(Arc::new))
                .await
                .unwrap_or_else(|_| Err(hghub_hpp::PluginError::internal("插件宿主初始化失败。")))
        }).await
    }
}

#[derive(Deserialize)]
struct Request {
    platform: HarmonyPlatform,
    command: Command,
}

#[derive(Deserialize)]
#[serde(tag = "name", content = "args")]
enum Command {
    #[serde(rename = "phone_remote")]
    Remote { command: PhoneCommand },
    #[serde(rename = "hpp_manage")]
    Plugin { action: String, params: Value },
    #[serde(rename = "app_boot")]
    Boot {},
    #[serde(rename = "security_set")]
    Security { strict: bool },
    #[serde(rename = "open_url")]
    OpenLink { url: String },
    #[serde(rename = "open_external_media")]
    OpenExternal { url: String },
}

async fn dispatch(request: Request) -> Result<Value, Value> {
    let platform = request.platform;
    SETTINGS.get_or_init(|| {
        network_policy::bind_security(&platform.storage);
        proxy::bind(&platform.storage);
    });
    match request.command {
        Command::Remote { command } => REMOTE.execute(&platform, command).await.map_err(|error| json!(error)),
        Command::Plugin { action, params } => {
            let manager = platform.plugin_manager().await.map_err(|error| json!(error))?;
            hghub_hpp::ipc::dispatch(manager, action, params).await.map_err(|error| json!(error))
        }
        Command::Boot {} => Ok(json!({ "strict_security": network_policy::strict_security(), "remember_window": false })),
        Command::Security { strict } => {
            network_policy::set_strict_security(strict).map_err(|message| json!({ "code": "settings", "message": message }))?;
            Ok(json!(network_policy::strict_security()))
        }
        Command::OpenLink { url } => network_policy::parse_target(&url)
            .map(|target| json!(target.as_str()))
            .map_err(|message| json!({ "code": "url", "message": message })),
        Command::OpenExternal { url } => {
            hghub_hpp::model::url(&url, true, true).map_err(|error| json!(error))?;
            Ok(json!(url))
        }
    }
}

pub type RemoteCallback = unsafe extern "C" fn(context: *mut c_void, reply: *mut c_char);

fn encode_reply(result: Result<Value, Value>) -> *mut c_char {
    let reply = match result {
        Ok(value) => json!({"ok":true,"value":value}),
        Err(error) => json!({"ok":false,"error":error}),
    };
    // JSON encoding escapes interior NUL characters.
    CString::new(reply.to_string()).unwrap().into_raw()
}

/// Submits a request asynchronously and delivers a Rust-allocated,
/// NUL-terminated JSON reply to `callback`. Release the reply once with
/// [`hghub_remote_free`].
///
/// # Safety
///
/// `input` must be non-null and cover `len` initialized bytes in one allocation,
/// readable and unmodified until this call returns, with `len <= isize::MAX`.
/// `callback` must be safe to invoke either synchronously on the calling thread
/// or later on a Tokio worker thread, and `context` must remain valid until
/// `callback` runs.
#[no_mangle]
pub unsafe extern "C" fn hghub_remote_submit(
    input: *const u8,
    len: usize,
    callback: RemoteCallback,
    context: *mut c_void,
) {
    // SAFETY: The caller keeps the input buffer readable for this call.
    let input = unsafe { slice::from_raw_parts(input, len) };
    let request: Request = match serde_json::from_slice(input) {
        Ok(request) => request,
        Err(_) => {
            let reply = encode_reply(Err(json!({"code":"request","message":"鸿蒙遥控请求格式无效。"})));
            // SAFETY: The caller guarantees `context` is valid for `callback`.
            unsafe { callback(context, reply) };
            return;
        }
    };
    let runtime = RUNTIME.get_or_init(|| Builder::new_multi_thread().worker_threads(4).enable_all().build());
    let runtime = match runtime.as_ref() {
        Ok(runtime) => runtime,
        Err(err) => {
            let reply = encode_reply(Err(json!({"code":"unavailable","message":format!("无法启动鸿蒙遥控连接：{err}")})));
            // SAFETY: The caller guarantees `context` is valid for `callback`.
            unsafe { callback(context, reply) };
            return;
        }
    };
    let ctx = context as usize;
    runtime.spawn(async move {
        let reply = encode_reply(dispatch(request).await);
        // SAFETY: `ctx` preserves the caller-owned pointer until `callback` runs once.
        unsafe { callback(ctx as *mut c_void, reply) };
    });
}

/// Releases a reply allocated by [`hghub_remote_submit`].
///
/// # Safety
///
/// `reply` must be the original pointer to a live reply with its original C
/// string length. This call consumes the allocation, so all other access must
/// end before calling it.
#[no_mangle]
pub unsafe extern "C" fn hghub_remote_free(reply: *mut c_char) {
    // SAFETY: The caller returns the original CString allocation for release.
    drop(unsafe { CString::from_raw(reply) });
}
