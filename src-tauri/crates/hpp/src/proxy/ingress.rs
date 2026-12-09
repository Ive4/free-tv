use super::embedded::Dial;
use fast_socks5::{
    server::Socks5ServerProtocol, util::target_addr::TargetAddr, ReplyError, Socks5Command,
};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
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
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "无法启动应用内代理入口")?;
        let addr = listener
            .local_addr()
            .map_err(|_| "无法读取应用内代理端口")?;
        let tickets = Tickets::default();
        let store = tickets.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = connections.join_next(), if !connections.is_empty() => {}
                    accepted = listener.accept(), if connections.len() < 256 => {
                        let Ok((socket, _)) = accepted else { break };
                        let store = store.clone();
                        connections.spawn(async move { serve(socket, &store).await });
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
        let endpoint = url::Url::parse(&format!("socks5h://hghub:{secret}@{}", self.addr))
            .map_err(|_| "无法构造应用内代理地址")?;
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

async fn serve(socket: TcpStream, tickets: &Tickets) {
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
    if let Ok(mut socket) = session
        .reply_success((Ipv4Addr::UNSPECIFIED, 0).into())
        .await
    {
        let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
    }
}
