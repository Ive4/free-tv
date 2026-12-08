use hghub_hpp::{PluginError, Result};
use keyring_core::{api::CredentialStoreApi, Entry, Error};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[cfg(target_os = "android")]
use android_native_keyring_store::Store;
#[cfg(target_os = "macos")]
use apple_native_keyring_store::keychain::Store;
#[cfg(target_os = "ios")]
use apple_native_keyring_store::protected::Store;
#[cfg(target_os = "windows")]
use windows_native_keyring_store::Store;
#[cfg(target_os = "linux")]
use zbus_secret_service_keyring_store::Store;

const SERVICE: &str = "com.freelove.player";
const ACCOUNT: &str = "webdav";
const LIBRARY_ACCOUNT: &str = "webdav-library";

#[derive(Deserialize, Serialize)]
struct Connection {
    url: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

fn entry(account: &str) -> keyring_core::Result<Entry> {
    #[cfg(target_os = "windows")]
    let modifiers = std::collections::HashMap::from([("persistence", "local")]);
    #[cfg(target_os = "windows")]
    let modifiers = Some(&modifiers);
    #[cfg(not(target_os = "windows"))]
    let modifiers = None;
    Store::new()?.build(SERVICE, account, modifiers)
}

fn storage_error() -> PluginError {
    PluginError::new("WEBDAV_CREDENTIALS", "无法访问系统保存的 WebDAV 连接")
}

fn read(account: &str) -> Result<Value> {
    match entry(account).and_then(|entry| entry.get_password()) {
        Ok(record) => {
            let connection: Connection =
                serde_json::from_str(&record).map_err(|_| storage_error())?;
            Ok(json!(connection))
        }
        Err(Error::NoEntry) => Ok(Value::Null),
        Err(_) => Err(storage_error()),
    }
}

fn write(account: &str, params: Value) -> Result<()> {
    let mut connection: Connection = serde_json::from_value(params).map_err(|_| storage_error())?;
    connection.url = connection.url.trim().to_owned();
    let record = serde_json::to_string(&connection).map_err(|_| storage_error())?;
    entry(account)
        .and_then(|entry| entry.set_password(&record))
        .map_err(|_| storage_error())
}

pub(crate) fn load() -> Result<Value> {
    read(ACCOUNT)
}

pub(crate) fn save(params: Value) -> Result<()> {
    write(ACCOUNT, params)
}

fn library_password() -> Result<Option<String>> {
    match entry(LIBRARY_ACCOUNT).and_then(|entry| entry.get_password()) {
        Ok(password) => Ok(Some(password)),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err(storage_error()),
    }
}

pub(crate) fn library_config() -> Result<Value> {
    Ok(json!({"configured":!load()?.is_null(),"enabled":library_password()?.is_some()}))
}

pub(crate) fn configure_library(params: &Value) -> Result<Value> {
    let enabled = params["enabled"].as_bool()
        .ok_or_else(|| PluginError::invalid("片库同步开关无效"))?;
    if enabled {
        if load()?.is_null() {
            return Err(PluginError::invalid("请先保存 WebDAV 连接"));
        }
        let password = params["backupPassword"].as_str().filter(|password| !password.is_empty())
            .ok_or_else(|| PluginError::invalid("请输入片库同步密码"))?;
        entry(LIBRARY_ACCOUNT).and_then(|entry| entry.set_password(password))
            .map_err(|_| storage_error())?;
    } else {
        match entry(LIBRARY_ACCOUNT).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(Error::NoEntry) => (),
            Err(_) => return Err(storage_error()),
        }
    }
    library_config()
}

pub(crate) fn library_sync_params(automatic: bool) -> Result<Option<Value>> {
    let Some(password) = library_password()? else {
        return if automatic { Ok(None) } else { Err(PluginError::invalid("请先启用片库同步")) };
    };
    let connection = load()?;
    if connection.is_null() {
        return Err(PluginError::invalid("请先保存 WebDAV 连接"));
    }
    Ok(Some(json!({"direction":"merge","connection":connection,"backupPassword":password})))
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn restores_the_saved_webdav_connection_from_windows_credentials() {
        let account = format!("webdav-test-{}", uuid::Uuid::new_v4());
        assert_eq!(read(&account).unwrap(), Value::Null);
        let connection = json!({
            "url": "https://example.test/dav/",
            "username": "test-account",
            "password": "test-only"
        });
        write(&account, connection.clone()).unwrap();
        let restored = read(&account);
        entry(&account).unwrap().delete_credential().unwrap();
        assert_eq!(restored.unwrap(), connection);
    }
}
