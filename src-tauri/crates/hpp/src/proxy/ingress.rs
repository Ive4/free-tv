use super::embedded::Dial;
use fast_socks5::{
    server::Socks5ServerProtocol, util::target_addr::TargetAddr, ReplyError, Socks5Command,
};
use std::{
    collections::HashMap,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
};
use uuid::Uuid;

type Tickets = Arc<Mutex<HashMap<String, Arc<Dial>>>>;

struct Lease {
    tickets: Tickets,
    secret: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(dial) = self.tickets.lock().unwrap().remove(&self.secret) {
            dial.cancel.cancel();
        }
    }
}

pub(super) struct Ingress {
    addr: SocketAddr,
    tickets: Tickets,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Ingress {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Ingress {
    pub(super) async fn bind() -> Result<Self, String> {
        crate::raise_nofile_limit();
        let listener = bind_loopback_listener().await.map_err(|err| {
            tracing::warn!(
                error = %err,
                kind = ?err.kind(),
                os_error = ?err.raw_os_error(),
                "failed to bind built-in proxy ingress"
            );
            describe_bind_error(&err)
        })?;
        let addr = listener
            .local_addr()
            .map_err(|_| "无法读取应用内代理端口")?;
        let tickets = Tickets::default();
        let store = tickets.clone();
        let bind_reply: SocketAddr = if addr.is_ipv6() {
            (IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0).into()
        } else {
            (IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0).into()
        };
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = connections.join_next(), if !connections.is_empty() => {}
                    accepted = listener.accept(), if connections.len() < 256 => {
                        match accepted {
                            Ok((socket, _)) => {
                                let store = store.clone();
                                connections.spawn(async move { serve(socket, &store, bind_reply).await });
                            }
                            Err(err) if matches!(
                                err.kind(),
                                ErrorKind::ConnectionAborted
                                    | ErrorKind::ConnectionReset
                                    | ErrorKind::Interrupted
                                    | ErrorKind::WouldBlock
                            ) => {}
                            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                        }
                    }
                }
            }
        });
        Ok(Self {
            addr,
            tickets,
            task,
        })
    }

    pub(super) fn configure(
        self: &Arc<Self>,
        builder: reqwest::ClientBuilder,
        dial: Arc<Dial>,
    ) -> Result<reqwest::ClientBuilder, String> {
        let secret = Uuid::new_v4().simple().to_string();
        let endpoint = ingress_endpoint(self.addr, &secret)?;
        self.tickets.lock().unwrap().insert(secret.clone(), dial);
        let lease = Lease {
            tickets: self.tickets.clone(),
            secret,
        };
        let ingress = self.clone();
        Ok(builder.no_proxy().proxy(reqwest::Proxy::custom(move |_| {
            let _lease = &lease;
            let _ingress = &ingress;
            Some(endpoint.clone())
        })))
    }
}

fn ingress_endpoint(addr: SocketAddr, secret: &str) -> Result<url::Url, String> {
    url::Url::parse(&format!("socks5h://hghub:{secret}@{addr}"))
        .map_err(|_| "无法构造应用内代理地址".to_owned())
}

fn is_fd_limit_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(code) if code == libc::EMFILE || code == libc::ENFILE) {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(4 | 10024)) {
        return true;
    }
    false
}

fn describe_bind_error(err: &std::io::Error) -> String {
    if is_fd_limit_error(err) {
        "无法启动应用内代理入口：打开的文件或连接过多".into()
    } else if err.kind() == ErrorKind::PermissionDenied {
        "无法启动应用内代理入口：系统拒绝本地端口监听".into()
    } else if err.kind() == ErrorKind::AddrNotAvailable {
        "无法启动应用内代理入口：本地回环地址不可用".into()
    } else {
        format!("无法启动应用内代理入口（{}）", err.kind())
    }
}

async fn bind_loopback_listener() -> std::io::Result<TcpListener> {
    let mut err = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
        Ok(listener) => return Ok(listener),
        Err(err) => err,
    };
    if is_fd_limit_error(&err) {
        crate::raise_nofile_limit();
        match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(listener) => return Ok(listener),
            Err(retry_err) => err = retry_err,
        }
    }
    if matches!(err.kind(), ErrorKind::AddrNotAvailable | ErrorKind::Unsupported) {
        if let Ok(listener) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await {
            return Ok(listener);
        }
    }
    Err(err)
}

async fn serve(socket: TcpStream, tickets: &Tickets, bind_reply: SocketAddr) {
    let setup = async {
        let (session, dial) =
            Socks5ServerProtocol::accept_password_auth(socket, |user, password| {
                if user != "hghub" {
                    return None;
                }
                tickets.lock().unwrap().get(&password).cloned()
            })
            .await
            .ok()?;
        let dial = dial?;
        let (session, command, target) = session.read_command().await.ok()?;
        let matches = match target {
            TargetAddr::Ip(address) => {
                address.ip().to_string() == dial.host && address.port() == dial.port
            }
            TargetAddr::Domain(host, port) => {
                host.eq_ignore_ascii_case(&dial.host) && port == dial.port
            }
        };
        if command != Socks5Command::TCPConnect || !matches {
            let _ = session.reply_error(&ReplyError::ConnectionNotAllowed).await;
            return None;
        }
        Some((session, dial))
    };
    let Ok(Some((session, dial))) = tokio::time::timeout(Duration::from_secs(1), setup).await
    else {
        return;
    };
    let result = tokio::select! {
        _ = dial.cancel.cancelled() => return,
        result = futures_util::FutureExt::boxed(dial.connect()) => result,
    };
    let Ok(mut upstream) = result else {
        let _ = session.reply_error(&ReplyError::HostUnreachable).await;
        return;
    };
    if let Ok(mut socket) = session.reply_success(bind_reply).await {
        let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_starts_loopback_ingress() {
        let ingress = Ingress::bind().await.expect("loopback ingress should bind");
        assert!(ingress.addr.ip().is_loopback());
        assert_ne!(ingress.addr.port(), 0);
    }

    #[test]
    fn endpoint_formats_ipv4_and_ipv6_loopback_addresses() {
        let v4 = ingress_endpoint(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080), "abc")
            .unwrap();
        assert_eq!(v4.as_str(), "socks5h://hghub:abc@127.0.0.1:8080");

        let v6 = ingress_endpoint(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8080), "abc")
            .unwrap();
        assert_eq!(v6.as_str(), "socks5h://hghub:abc@[::1]:8080");
    }

    #[test]
    fn bind_error_messages_surface_causes() {
        let denied = std::io::Error::from(ErrorKind::PermissionDenied);
        assert!(describe_bind_error(&denied).contains("系统拒绝本地端口监听"));

        let unavail = std::io::Error::from(ErrorKind::AddrNotAvailable);
        assert!(describe_bind_error(&unavail).contains("本地回环地址不可用"));

        #[cfg(unix)]
        let too_many = std::io::Error::from_raw_os_error(libc::EMFILE);
        #[cfg(windows)]
        let too_many = std::io::Error::from_raw_os_error(10024);
        assert!(describe_bind_error(&too_many).contains("打开的文件或连接过多"));
    }
}
