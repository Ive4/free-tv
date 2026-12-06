use crate::{
    tv_pairing::{load_json, save_json, unix_seconds, REQUEST_TTL},
    tv_remote::{connect_context, Action, PLUGIN_TRANSFER_BYTES},
    tv_remote_tls::{self as tls, Proof},
};
use axum::{body::Bytes, http::Method};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    future::Future,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub address: SocketAddr,
}

#[derive(Deserialize)]
pub struct Signature {
    pub public_key: String,
    pub signature: String,
}

pub trait PhonePlatform: Sync {
    fn storage(&self) -> impl Future<Output = Result<PathBuf, String>> + Send;
    fn device_name(&self) -> impl Future<Output = Result<String, String>> + Send;
    fn discover(&self) -> impl Future<Output = Result<Vec<Device>, String>> + Send;
    fn sign(&self, payload: String) -> Result<Signature, String>;
    fn export_plugins(&self, ids: Vec<String>) -> impl Future<Output = Result<Value, String>> + Send;
}

#[derive(Default)]
pub struct PhoneRemote(Mutex<Client>);

#[derive(Default)]
struct Client {
    discovered: BTreeMap<String, Device>,
    session: Option<Session>,
    pending_takeover: Option<PendingTakeover>,
}

struct PendingTakeover {
    device: Device,
    code: Option<String>,
    expected: Uuid,
}

#[derive(Clone)]
struct Session {
    device: Device,
    token: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    device: Device,
    credential: String,
    remark: String,
    last_connected: u64,
    needs_approval: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct Attempt {
    device: Device,
    id: Uuid,
    credential: String,
    comparison: String,
    #[serde(default)]
    expires_at: u64,
}

#[derive(Default, Deserialize, Serialize)]
struct Profile {
    tvs: BTreeMap<String, Saved>,
    attempt: Option<Attempt>,
    smart: bool,
    #[serde(default)]
    voice_disabled: bool,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PhoneCommand {
    List { refresh: bool },
    Request { id: String },
    Scan { link: String },
    Connect { id: String },
    Takeover { takeover: Uuid },
    PairStatus,
    CancelPair,
    Rename { id: String, remark: String },
    Forget { id: String, local_only: bool },
    LoadPage,
    State { playback: Option<Uuid>, page: Option<usize> },
    Action { id: u32, action: Action },
    TransferPlugins { id: u32, ids: Vec<String> },
    Disconnect,
    Smart { enabled: bool },
    VoicePreference { enabled: bool },
    ScanCamera,
    VoiceStatus,
    VoiceModelDownload,
    VoiceModelProgress,
    VoicePrepare,
    VoiceListen,
    VoiceProgress,
    VoiceStop,
    VoiceCancel,
    VoiceSettings,
}

#[derive(Serialize)]
pub struct ClientError {
    code: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    takeover: Option<Uuid>,
}

impl From<String> for ClientError {
    fn from(message: String) -> Self {
        Self {
            code: "unavailable".into(),
            message,
            takeover: None,
        }
    }
}

fn error(code: &str, message: &str) -> ClientError {
    ClientError {
        code: code.into(),
        message: message.into(),
        takeover: None,
    }
}

fn valid_address(address: SocketAddr) -> bool {
    if address.port() == 0 {
        return false;
    }
    match address.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local(),
    }
}

fn scanned(link: &str) -> Result<(Device, String), ClientError> {
    const INVALID: &str = "请扫描 FreeTV 电视端的手机遥控二维码。";
    let url = url::Url::parse(link.trim()).map_err(|_| error("qr", INVALID))?;
    let Some(url::Host::Ipv4(ip)) = url.host() else {
        return Err(error("qr", INVALID));
    };
    if url.scheme() != "http"
        || url.path() != "/"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
    {
        return Err(error("qr", INVALID));
    }
    let (code, endpoint) = url
        .fragment()
        .and_then(|value| value.split_once('.'))
        .ok_or_else(|| error("qr", INVALID))?;
    let (port, id) = endpoint
        .split_once('.')
        .ok_or_else(|| error("qr", INVALID))?;
    let port = port.parse::<u16>().map_err(|_| error("qr", INVALID))?;
    let address = SocketAddr::from((ip, port));
    if !valid_address(address)
        || code.len() != 32
        || !code.bytes().all(|ch| ch.is_ascii_hexdigit())
        || !tls::validate_id(id)
    {
        return Err(error("qr", INVALID));
    }
    Ok((
        Device {
            id: id.into(),
            name: "FreeTV 电视".into(),
            address,
        },
        code.into(),
    ))
}

fn decoded<T: serde::de::DeserializeOwned>(reply: tls::Reply) -> Result<T, ClientError> {
    let body = checked(reply)?.body;
    serde_json::from_slice(&body).map_err(|_| error("version", "电视遥控版本不兼容。"))
}

fn checked(reply: tls::Reply) -> Result<tls::Reply, ClientError> {
    if reply.status.is_success() {
        return Ok(reply);
    }
    Err(
        serde_json::from_slice::<ServerError>(&reply.body).map_or_else(
            |_| error("tv", "电视拒绝了操作。"),
            |value| ClientError {
                code: value.code,
                message: value.message,
                takeover: value.takeover,
            },
        ),
    )
}

#[derive(Deserialize)]
struct ServerError {
    code: String,
    message: String,
    takeover: Option<Uuid>,
}

async fn signed(
    app: &impl PhonePlatform,
    device: &Device,
    path: &str,
    operation: &str,
    credential: &str,
    context: &str,
    fields: Value,
) -> Result<tls::Reply, ClientError> {
    if !valid_address(device.address) {
        return Err(error("offline", "未找到此电视的局域网地址。"));
    }
    tls::request(
        device.address,
        &device.id,
        Method::POST,
        path,
        None,
        |binding| {
            let signed = app.sign(
                URL_SAFE_NO_PAD.encode(binding.proof_bytes(operation, credential, context)),
            )?;
            let mut proof = serde_json::to_value(Proof {
                public_key: signed.public_key,
                signature: signed.signature,
                credential: credential.to_owned(),
            })
            .map_err(|err| err.to_string())?;
            proof.as_object_mut().expect("Proof is an object").extend(
                fields
                    .as_object()
                    .expect("request fields are an object")
                    .clone(),
            );
            Ok(Bytes::from(proof.to_string()))
        },
    )
    .await
    .map_err(|err| {
        if err.submitted {
            error("unconfirmed", &err.message)
        } else {
            error("offline", &err.message)
        }
    })
}

impl Session {
    async fn request(&self, path: &str, body: Option<Value>) -> Result<tls::Reply, ClientError> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let value = body.map_or_else(Bytes::new, |json| Bytes::from(json.to_string()));
        if path == "/v1/plugin-transfer" && value.len() > PLUGIN_TRANSFER_BYTES {
            return Err(error("pluginTransfer", "本次发送的插件超过 16 MiB，请分批发送。"));
        }
        let reply = tls::request(
            self.device.address,
            &self.device.id,
            method,
            path,
            Some(&self.token),
            |_| Ok(value),
        )
        .await
        .map_err(|err| error("offline", &err.message))?;
        checked(reply)
    }
}

#[derive(Deserialize)]
struct Connected {
    token: String,
    version: u32,
}

impl Client {
    fn drop_unreachable_session(&mut self) {
        if let Some(session) = self.session.take() {
            self.discovered.remove(&session.device.id);
        }
    }

    async fn open_session(
        &mut self,
        app: &impl PhonePlatform,
        device: Device,
        credential: &str,
        code: Option<String>,
        takeover: Option<Uuid>,
    ) -> Result<Value, ClientError> {
        let context = connect_context(code.as_deref().unwrap_or_default(), takeover);
        let reply = signed(
            app,
            &device,
            "/v1/connect",
            "connect",
            credential,
            &context,
            json!({ "code": code, "takeover": takeover }),
        )
        .await?;
        let Connected { token, version } = decoded(reply)?;
        if version != 1 {
            return Err(error("version", "电视遥控版本不兼容。"));
        }
        let previous = self.session.replace(Session {
            device: device.clone(),
            token,
        });
        if let Some(previous) = previous.filter(|previous| previous.device.id != device.id) {
            let _ = previous.request("/v1/disconnect", Some(json!({}))).await;
        }
        Ok(json!({ "kind": "connected", "id": device.id, "name": device.name }))
    }

    async fn connect_saved(
        &mut self,
        app: &impl PhonePlatform,
        file: &Path,
        profile: &mut Profile,
        device: Device,
        code: Option<String>,
        takeover: Option<Uuid>,
    ) -> Result<Value, ClientError> {
        self.pending_takeover = None;
        let saved = profile
            .tvs
            .get_mut(&device.id)
            .ok_or_else(|| error("needsApproval", "请先申请配对。"))?;
        let response = self
            .open_session(
                app,
                device.clone(),
                &saved.credential,
                code.clone(),
                takeover,
            )
            .await;
        match &response {
            Ok(_) => {
                saved.device.address = device.address;
                saved.last_connected = unix_seconds();
                saved.needs_approval = false;
                save_json(file, profile)?;
            }
            Err(err) if matches!(err.code.as_str(), "needsApproval" | "blocked") => {
                saved.needs_approval = true;
                save_json(file, profile)?;
            }
            Err(ClientError {
                takeover: Some(expected),
                ..
            }) => {
                self.pending_takeover = Some(PendingTakeover {
                    device: device.clone(),
                    code,
                    expected: *expected,
                });
                return Ok(
                    json!({ "kind": "occupied", "name": device.name, "takeover": expected }),
                );
            }
            _ => {}
        }
        response
    }

    async fn start_pair(
        &self,
        app: &impl PhonePlatform,
        file: &Path,
        profile: &mut Profile,
        device: Device,
        code: Option<String>,
    ) -> Result<Value, ClientError> {
        if profile.attempt.is_some() {
            return Err(error("pending", "请先处理当前配对申请。"));
        }
        let name = app.device_name().await?;
        let name: String = name
            .chars()
            .filter(|c| !c.is_control())
            .take(60)
            .collect::<String>()
            .trim()
            .to_owned();
        let name = if name.is_empty() {
            "FreeTV 手机".into()
        } else {
            name
        };
        let mut attempt = Attempt {
            device,
            id: Uuid::new_v4(),
            credential: tls::new_credential()?,
            comparison: String::new(),
            expires_at: unix_seconds() + REQUEST_TTL.as_secs(),
        };
        profile.attempt = Some(attempt.clone());
        save_json(file, profile)?;
        let context = format!(
            "{}\0{}\0{name}",
            attempt.id,
            code.as_deref().unwrap_or_default()
        );
        let response = signed(
            app,
            &attempt.device,
            "/v1/pair",
            "pair",
            &attempt.credential,
            &context,
            json!({ "id": attempt.id, "name": name, "code": code }),
        )
        .await;
        match response {
            Ok(reply) => {
                let reply = match checked(reply) {
                    Ok(reply) => reply,
                    Err(err) => {
                        profile.attempt = None;
                        save_json(file, profile)?;
                        return Err(err);
                    }
                };
                if code.is_none() {
                    attempt.comparison = reply.comparison;
                }
                profile.attempt = Some(attempt);
                save_json(file, profile)?;
                Ok(pending_view(profile))
            }
            // Keep the credential so status can recover an approval when the response is lost.
            Err(err) if err.code == "unconfirmed" => Ok(pending_view(profile)),
            Err(err) => {
                profile.attempt = None;
                save_json(file, profile)?;
                Err(err)
            }
        }
    }
}

fn pending_view(profile: &Profile) -> Value {
    match &profile.attempt {
        Some(attempt) => {
            json!({"kind":"waiting","comparison":attempt.comparison,"name":attempt.device.name})
        }
        None => json!({"kind":"idle"}),
    }
}

impl PhoneCommand {
    pub fn local_method(&self) -> Option<&'static str> {
        Some(match self {
            PhoneCommand::ScanCamera => "scanQr",
            PhoneCommand::VoiceStatus => "voiceStatus",
            PhoneCommand::VoicePrepare => "voicePrepare",
            PhoneCommand::VoiceListen => "voiceListen",
            PhoneCommand::VoiceProgress => "voiceProgress",
            PhoneCommand::VoiceStop => "voiceStop",
            PhoneCommand::VoiceCancel => "voiceCancel",
            PhoneCommand::VoiceSettings => "voiceSettings",
            _ => return None,
        })
    }
}

impl PhoneRemote {
    pub async fn execute(
        &self,
        app: &impl PhonePlatform,
        command: PhoneCommand,
    ) -> Result<Value, ClientError> {
        match command {
            PhoneCommand::VoiceModelDownload => {
                let storage = app.storage().await?;
                return Ok(json!(crate::speech_model::start(storage)));
            }
            PhoneCommand::VoiceModelProgress => return Ok(json!(crate::speech_model::progress())),
            _ => {}
        }
        let mut client = self.0.lock().await;
        let file = app.storage().await?.join("phone-remote.json");
        let mut profile: Profile = load_json(&file)?.unwrap_or_default();
        if profile
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.expires_at <= unix_seconds())
        {
            profile.attempt = None;
            save_json(&file, &profile)?;
            if matches!(command, PhoneCommand::PairStatus) {
                return Ok(json!({ "kind": "expired" }));
            }
        }
        match command {
            PhoneCommand::List { refresh } => {
                let mut discovery_error = None;
                if refresh {
                    let discovered =
                        tokio::time::timeout(Duration::from_secs(5), app.discover()).await;
                    client.discovered = match discovered {
                        Ok(Ok(devices)) => devices
                            .into_iter()
                            .filter(|device| {
                                tls::validate_id(&device.id) && valid_address(device.address)
                            })
                            .map(|device| (device.id.clone(), device))
                            .collect(),
                        Ok(Err(err)) => {
                            discovery_error = Some(err);
                            BTreeMap::new()
                        }
                        Err(_) => {
                            discovery_error = Some("局域网发现超时。".into());
                            BTreeMap::new()
                        }
                    };
                }
                let saved: Vec<_> = profile.tvs.values().map(|saved| json!({
                "id": saved.device.id, "name": saved.device.name, "remark": saved.remark,
                "online": client.discovered.contains_key(&saved.device.id),
                "connected": client.session.as_ref().is_some_and(|session| session.device.id == saved.device.id),
                "lastConnected": saved.last_connected, "needsApproval": saved.needs_approval,
            })).collect();
                let nearby: Vec<_> = client
                    .discovered
                    .values()
                    .filter(|device| !profile.tvs.contains_key(&device.id))
                    .collect();
                Ok(
                    json!({ "saved": saved, "nearby": nearby, "error": discovery_error, "smart": profile.smart, "voiceEnabled": !profile.voice_disabled, "pending": pending_view(&profile) }),
                )
            }
            PhoneCommand::Request { id } => {
                let device = client
                    .discovered
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| error("offline", "请刷新列表或扫描电视二维码。"))?;
                client
                    .start_pair(app, &file, &mut profile, device, None)
                    .await
            }
            PhoneCommand::Scan { link } => {
                let (mut device, code) = scanned(&link)?;
                if let Some(discovered) = client.discovered.get(&device.id) {
                    device.name = discovered.name.clone();
                }
                if let Some(saved) = profile.tvs.get(&device.id) {
                    device.name = saved.device.name.clone();
                    if !saved.needs_approval {
                        let result = client
                            .connect_saved(
                                app,
                                &file,
                                &mut profile,
                                device.clone(),
                                Some(code.clone()),
                                None,
                            )
                            .await;
                        if !matches!(&result, Err(err) if err.code == "needsApproval") {
                            return result;
                        }
                    }
                }
                client
                    .start_pair(app, &file, &mut profile, device, Some(code))
                    .await
            }
            PhoneCommand::Connect { id } => {
                let device = client.discovered.get(&id).cloned().ok_or_else(|| {
                    error("offline", "暂未发现电视，请刷新列表或扫描电视二维码。")
                })?;
                client
                    .connect_saved(app, &file, &mut profile, device, None, None)
                    .await
            }
            PhoneCommand::Takeover { takeover } => {
                let pending = client
                    .pending_takeover
                    .take()
                    .filter(|pending| pending.expected == takeover)
                    .ok_or_else(|| error("expired", "接管请求已失效，请重新连接。"))?;
                client
                    .connect_saved(
                        app,
                        &file,
                        &mut profile,
                        pending.device,
                        pending.code,
                        Some(takeover),
                    )
                    .await
            }
            PhoneCommand::PairStatus => {
                let Some(attempt) = profile.attempt.clone() else {
                    return Ok(pending_view(&profile));
                };
                let reply = signed(
                    app,
                    &attempt.device,
                    "/v1/pair/status",
                    "status",
                    &attempt.credential,
                    &attempt.id.to_string(),
                    json!({"id":attempt.id}),
                )
                .await?;
                let result: Value = decoded(reply)?;
                if result["status"] == "waiting" {
                    return Ok(pending_view(&profile));
                }
                profile.attempt = None;
                if result["status"] != "approved" {
                    save_json(&file, &profile)?;
                    return Ok(json!({"kind":result["status"]}));
                }
                let remark = profile
                    .tvs
                    .get(&attempt.device.id)
                    .map(|saved| saved.remark.clone())
                    .unwrap_or_default();
                profile.tvs.insert(
                    attempt.device.id.clone(),
                    Saved {
                        device: attempt.device.clone(),
                        credential: attempt.credential,
                        remark,
                        last_connected: 0,
                        needs_approval: false,
                    },
                );
                save_json(&file, &profile)?;
                client
                    .connect_saved(app, &file, &mut profile, attempt.device, None, None)
                    .await
            }
            PhoneCommand::CancelPair => {
                if let Some(attempt) = profile.attempt.take() {
                    save_json(&file, &profile)?;
                    if let Ok(reply) = signed(
                        app,
                        &attempt.device,
                        "/v1/pair/cancel",
                        "cancel",
                        &attempt.credential,
                        &attempt.id.to_string(),
                        json!({"id":attempt.id}),
                    )
                    .await
                    {
                        checked(reply)?;
                    }
                }
                Ok(json!({ "kind": "idle" }))
            }
            PhoneCommand::Rename { id, remark } => {
                if remark.chars().count() > 48 {
                    return Err(error("name", "设备备注最多 48 个字符。"));
                }
                let saved = profile
                    .tvs
                    .get_mut(&id)
                    .ok_or_else(|| error("needsApproval", "没有该电视的配对记录。"))?;
                saved.remark = remark.trim().into();
                save_json(&file, &profile)?;
                Ok(json!(null))
            }
            PhoneCommand::Forget { id, local_only } => {
                if let Some(saved) = profile.tvs.get(&id) {
                    if !local_only {
                        let device = client.discovered.get(&id).unwrap_or(&saved.device);
                        let reply = signed(
                            app,
                            device,
                            "/v1/forget",
                            "forget",
                            &saved.credential,
                            "",
                            json!({}),
                        )
                        .await?;
                        checked(reply)?;
                    }
                    profile.tvs.remove(&id);
                    save_json(&file, &profile)?;
                }
                if client
                    .session
                    .as_ref()
                    .is_some_and(|session| session.device.id == id)
                {
                    client.session = None;
                }
                Ok(json!(null))
            }
            PhoneCommand::LoadPage => {
                if client.session.is_none() {
                    return Err(error("disconnected", "请先连接电视。"));
                }
                Ok(json!({
                    "html": crate::WEB,
                    "css": crate::CSS,
                    "smartCommands": profile.smart,
                    "speechEnabled": !profile.voice_disabled,
                }))
            }
            PhoneCommand::State { .. } | PhoneCommand::Action { .. } | PhoneCommand::TransferPlugins { .. } => {
                let session = client
                    .session
                    .as_ref()
                    .ok_or_else(|| error("disconnected", "请先连接电视。"))?;
                let result = match command {
                    PhoneCommand::State { playback, page } => {
                        let mut path = "/v1/state".to_owned();
                        if let Some(id) = playback {
                            path.push_str(&format!("?playback={id}"));
                            if let Some(page) = page {
                                path.push_str(&format!("&page={page}"));
                            }
                        }
                        session.request(&path, None).await
                    }
                    PhoneCommand::Action { id, action } => {
                        session
                            .request("/v1/action", Some(json!({"id":id,"action":action})))
                            .await
                    }
                    PhoneCommand::TransferPlugins { id, ids } => {
                        let plugins = app.export_plugins(ids).await?;
                        session.request("/v1/plugin-transfer", Some(json!({"id":id,"plugins":plugins}))).await
                    }
                    _ => unreachable!(),
                };
                if matches!(&result, Err(err) if err.code == "offline") {
                    client.drop_unreachable_session();
                } else if matches!(&result, Err(err) if err.code == "disconnected") {
                    if let Some(saved) = profile.tvs.get_mut(&session.device.id) {
                        let check = signed(
                            app,
                            &session.device,
                            "/v1/check",
                            "check",
                            &saved.credential,
                            "",
                            json!({}),
                        )
                        .await
                        .and_then(checked);
                        if matches!(check, Err(err) if matches!(err.code.as_str(), "needsApproval" | "blocked"))
                        {
                            saved.needs_approval = true;
                            save_json(&file, &profile)?;
                        }
                    }
                    client.session = None;
                }
                decoded(result?)
            }
            PhoneCommand::Disconnect => {
                if let Some(session) = client.session.take() {
                    let result = session.request("/v1/disconnect", Some(json!({}))).await;
                    if let Err(err) = result {
                        if err.code != "disconnected" {
                            return Err(err);
                        }
                    }
                }
                Ok(json!(null))
            }
            PhoneCommand::Smart { enabled } => {
                profile.smart = enabled;
                save_json(&file, &profile)?;
                Ok(json!({ "smartCommands": enabled }))
            }
            PhoneCommand::VoicePreference { enabled } => {
                profile.voice_disabled = !enabled;
                save_json(&file, &profile)?;
                Ok(json!(null))
            }
            _ => Err(error("unavailable", "该功能由手机系统提供。")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connected_phone_loads_its_own_remote_page() {
        struct TestPhone(PathBuf);
        impl PhonePlatform for TestPhone {
            async fn export_plugins(&self, _ids: Vec<String>) -> Result<Value, String> {
                unreachable!()
            }
            async fn storage(&self) -> Result<PathBuf, String> {
                Ok(self.0.clone())
            }
            async fn device_name(&self) -> Result<String, String> {
                unreachable!()
            }
            async fn discover(&self) -> Result<Vec<Device>, String> {
                unreachable!()
            }
            fn sign(&self, _: String) -> Result<Signature, String> {
                unreachable!()
            }
        }

        let storage = tempfile::tempdir().unwrap();
        let platform = TestPhone(storage.path().to_owned());
        let remote = PhoneRemote(Mutex::new(Client {
            session: Some(Session {
                device: Device {
                    id: tls::id_for(b"tv"),
                    name: "PC".into(),
                    address: "127.0.0.1:0".parse().unwrap(),
                },
                token: "session".into(),
            }),
            ..Client::default()
        }));
        let page = remote
            .execute(&platform, PhoneCommand::LoadPage)
            .await
            .map_err(|error| error.message)
            .unwrap();
        assert_eq!(page["html"], crate::WEB);
        assert_eq!(page["css"], crate::CSS);
    }

    #[test]
    fn scan_reads_only_local_hghub_remote_qr() {
        let id = tls::id_for(b"tv");
        let code = "abcdef0102030405060708090a0b0c0d";
        let link = format!("http://192.168.0.5:1234/#{code}.4321.{id}");
        let (device, ticket) = scanned(&link).ok().unwrap();
        assert_eq!(device.id, id);
        assert_eq!(device.address.port(), 4321);
        assert_eq!(ticket, code);
        assert!(scanned(&link.replace("192.168.0.5", "8.8.8.8")).is_err());
        assert!(scanned(&link.replace("4321", "0")).is_err());
    }
}
