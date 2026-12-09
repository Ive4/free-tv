use hghub_remote_core::phone_remote::{
    ClientError, Device, PhoneCommand, PhonePlatform, PhoneRemote, Signature,
};
use serde::Deserialize;
use std::{net::IpAddr, path::PathBuf};

#[cfg(mobile)]
pub use mobile::init;

#[derive(Deserialize, PartialEq, Eq)]
pub struct TvEndpoint {
    pub address: IpAddr,
    pub network: Option<String>,
}

#[cfg(mobile)]
mod mobile {
    use serde::{de::DeserializeOwned, Serialize};
    use tauri::{
        plugin::{Builder, PluginHandle, TauriPlugin},
        Manager, Wry,
    };

    #[cfg(target_os = "ios")]
    tauri::ios_plugin_binding!(init_plugin_hghub_remote);

    pub struct RemotePlatform(PluginHandle<Wry>);

    pub fn init() -> TauriPlugin<Wry> {
        Builder::<Wry, ()>::new("remote-platform")
            .setup(|app, plugin| {
                #[cfg(target_os = "android")]
                let handle =
                    plugin.register_android_plugin("com.freelove.player", "RemotePlatformPlugin")?;
                #[cfg(target_os = "ios")]
                let handle = plugin.register_ios_plugin(init_plugin_hghub_remote)?;
                app.manage(RemotePlatform(handle));
                Ok(())
            })
            .build()
    }

    pub async fn call<T: DeserializeOwned>(
        app: &tauri::AppHandle,
        command: &str,
        args: impl Serialize,
    ) -> Result<T, String> {
        let platform = app.state::<RemotePlatform>();
        platform
            .0
            .run_mobile_plugin_async(command, args)
            .await
            .map_err(|err| err.to_string())
    }

    pub fn sign(app: &tauri::AppHandle, payload: String) -> Result<super::Signature, String> {
        let platform = app.state::<RemotePlatform>();
        platform
            .0
            .run_mobile_plugin("sign", serde_json::json!({ "payload": payload }))
            .map_err(|err| err.to_string())
    }
}

#[cfg(mobile)]
pub use mobile::{call, sign};

#[cfg(not(mobile))]
pub async fn call<T: serde::de::DeserializeOwned>(
    _: &tauri::AppHandle,
    _: &str,
    _: impl serde::Serialize,
) -> Result<T, String> {
    Err("此功能需要 FreeTV 手机 App。".into())
}

#[cfg(not(mobile))]
pub fn sign(_: &tauri::AppHandle, _: String) -> Result<Signature, String> {
    Err("此功能需要 FreeTV 手机 App。".into())
}

pub struct Advertisement(#[cfg(desktop)] mdns_sd::ServiceDaemon);

#[cfg(desktop)]
impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

pub async fn storage(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    #[cfg(mobile)]
    {
        #[derive(Deserialize)]
        struct Location {
            path: PathBuf,
        }
        Ok(call::<Location>(app, "remoteStorage", ()).await?.path)
    }
    #[cfg(not(mobile))]
    {
        use tauri::Manager;
        Ok(app
            .path()
            .app_data_dir()
            .map_err(|err| err.to_string())?
            .join("remote"))
    }
}

pub async fn advertise(
    app: &tauri::AppHandle,
    id: &str,
    port: u16,
    endpoint: &TvEndpoint,
) -> Result<Advertisement, String> {
    #[cfg(target_os = "android")]
    {
        call::<serde_json::Value>(
            app,
            "advertise",
            serde_json::json!({ "id": id, "port": port, "network": endpoint.network }),
        )
        .await?;
    }
    #[cfg(desktop)]
    {
        use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};

        let _ = app;
        let short_id = &id[..6];
        let service = ServiceInfo::new(
            "_hghub-remote._tcp.local.",
            &format!("FreeTV PC {short_id}"),
            &format!("hghub-{short_id}.local."),
            endpoint.address,
            port,
            &[("id", id), ("name", "FreeTV 电脑")][..],
        )
        .map_err(|err| err.to_string())?;
        let advertisement = Advertisement(ServiceDaemon::new().map_err(|err| err.to_string())?);
        advertisement.0.disable_interface(IfKind::All).map_err(|err| err.to_string())?;
        advertisement.0.enable_interface(IfKind::Addr(endpoint.address)).map_err(|err| err.to_string())?;
        advertisement.0.register(service).map_err(|err| err.to_string())?;
        Ok(advertisement)
    }
    #[cfg(target_os = "ios")]
    let _ = (app, id, port, endpoint);
    #[cfg(mobile)]
    Ok(Advertisement())
}

pub async fn stop_advertising(app: &tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        call::<serde_json::Value>(app, "stopAdvertising", ()).await?;
    }
    #[cfg(not(target_os = "android"))]
    let _ = app;
    Ok(())
}

#[cfg(target_os = "android")]
pub async fn tv_address(app: &tauri::AppHandle) -> Result<TvEndpoint, String> {
    call(app, "tvAddress", ()).await
}

#[cfg(target_os = "windows")]
#[allow(
    unsafe_code,
    reason = "Win32 GetAdaptersAddresses FFI with documented SAFETY invariants"
)]
pub fn windows_lan_address() -> std::io::Result<Option<IpAddr>> {
    use std::{mem, net::Ipv4Addr};
    use windows::Win32::{
        Foundation::ERROR_BUFFER_OVERFLOW,
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::{AF_INET, SOCKADDR_IN},
    };

    let mut size = 15 * 1024;
    for _ in 0..3 {
        let mut buffer = vec![0u64; (size as usize).div_ceil(mem::size_of::<u64>())];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `first` points to `buffer`, sized to `size` bytes and aligned to `u64`.
        let status = unsafe { GetAdaptersAddresses(u32::from(AF_INET.0), GAA_FLAG_INCLUDE_GATEWAYS, None, Some(first), &mut size) };
        if status == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if status != 0 {
            return Err(std::io::Error::from_raw_os_error(status as i32));
        }
        let mut adapter = first;
        // SAFETY: `GetAdaptersAddresses` succeeded and populated a valid linked list inside `buffer`.
        while let Some(info) = unsafe { adapter.as_ref() } {
            if info.OperStatus == IfOperStatusUp
                && matches!(info.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
                && !info.FirstGatewayAddress.is_null()
            {
                let mut addr = info.FirstUnicastAddress;
                // SAFETY: `FirstUnicastAddress` and `Next` are valid nodes inside `buffer` while `buffer` lives.
                while let Some(unicast) = unsafe { addr.as_ref() } {
                    // SAFETY: `lpSockaddr` points to a valid `SOCKADDR` within `buffer` when non-null.
                    if let Some(socket) = unsafe { unicast.Address.lpSockaddr.as_ref() } {
                        if socket.sa_family == AF_INET {
                            // SAFETY: `sa_family == AF_INET` guarantees `lpSockaddr` is an initialized `SOCKADDR_IN`.
                            if let Some(v4) = unsafe { unicast.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() } {
                                // SAFETY: `S_un.S_addr` is valid for an initialized IPv4 `SOCKADDR_IN`.
                                let ip = Ipv4Addr::from(unsafe { v4.sin_addr.S_un.S_addr.to_ne_bytes() });
                                if ip.is_private() {
                                    return Ok(Some(ip.into()));
                                }
                            }
                        }
                    }
                    addr = unicast.Next;
                }
            }
            adapter = info.Next;
        }
        return Ok(None);
    }
    Err(std::io::Error::from_raw_os_error(ERROR_BUFFER_OVERFLOW.0 as i32))
}

struct TauriPhone<'a>(&'a tauri::AppHandle);

#[tauri::command]
pub async fn android_dock_inset(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    call(&app, "dockInset", ()).await
}

impl PhonePlatform for TauriPhone<'_> {
    async fn export_plugins(&self, ids: Vec<String>) -> Result<serde_json::Value, String> {
        use tauri::Manager;
        let host = self.0.state::<crate::plugins::PluginHost>();
        let manager = host.manager(self.0).await.map_err(|error| error.message)?;
        let files = manager.export_plugin_files(&ids).await.map_err(|error| error.message)?;
        Ok(serde_json::json!(files))
    }
    async fn storage(&self) -> Result<PathBuf, String> {
        storage(self.0).await
    }

    async fn device_name(&self) -> Result<String, String> {
        #[derive(Deserialize)]
        struct DeviceName {
            name: String,
        }
        Ok(call::<DeviceName>(self.0, "deviceName", ()).await?.name)
    }

    async fn discover(&self) -> Result<Vec<Device>, String> {
        #[derive(Deserialize)]
        struct Discovery {
            devices: Vec<Device>,
        }
        Ok(call::<Discovery>(self.0, "discover", ()).await?.devices)
    }

    fn sign(&self, payload: String) -> Result<Signature, String> {
        sign(self.0, payload)
    }
}

#[tauri::command]
pub async fn phone_remote(
    app: tauri::AppHandle,
    state: tauri::State<'_, PhoneRemote>,
    command: PhoneCommand,
) -> Result<serde_json::Value, ClientError> {
    if let Some(method) = command.local_method() {
        return call(&app, method, ()).await.map_err(ClientError::from);
    }
    state.execute(&TauriPhone(&app), command).await
}
