use super::Route;
use std::collections::VecDeque;
use url::Url;

#[derive(Default)]
pub(crate) struct RequestPlan {
    pub(crate) preferred: Option<bool>,
    pub(crate) switched: Option<(String, bool)>,
}

pub(crate) struct Routes {
    id: uuid::Uuid,
    revision: u64,
    sequence: u64,
    recent: VecDeque<(String, u64, u64, bool)>,
}

impl Default for Routes {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            revision: 0,
            sequence: 0,
            recent: VecDeque::new(),
        }
    }
}

impl Routes {
    pub(crate) fn fingerprint(&self) -> String {
        format!("{}:{}", self.id, self.revision)
    }

    pub(crate) fn known(&self, origin: &str, generation: u64) -> Option<bool> {
        self.recent
            .iter()
            .find(|(site, version, _, _)| site == origin && *version == generation)
            .map(|(_, _, _, proxy)| *proxy)
    }

    pub(crate) fn start(&mut self, origin: &str, generation: u64) -> (u64, bool) {
        self.sequence = self.sequence.wrapping_add(1);
        let proxy = self.known(origin, generation).unwrap_or(false);
        (self.sequence, proxy)
    }

    pub(crate) fn remember(&mut self, origin: String, generation: u64, sequence: u64, proxy: bool) {
        if generation != super::generation() {
            return;
        }
        if let Some(index) = self.recent.iter().position(|entry| entry.0 == origin) {
            let (_, version, previous, used_proxy) = &self.recent[index];
            if *previous > sequence {
                return;
            }
            if *version == generation && *used_proxy != proxy {
                self.revision = self.revision.wrapping_add(1);
            }
            self.recent.remove(index);
        }
        self.recent
            .push_front((origin, generation, sequence, proxy));
        self.recent.truncate(64);
    }
}

pub(crate) fn concrete_proxy(route: &Route, target: &Url) -> Option<Route> {
    match route {
        Route::System => {
            if let Some(url) = std::env::var("HGHUB_PROXY")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(super::platform_proxy)
            {
                return Some(Route::Custom(url));
            }
            let uri = target.as_str().parse().ok()?;
            let matcher = hyper_util::client::proxy::matcher::Matcher::from_system();
            let matched = matcher.intercept(&uri)?;
            let mut url = Url::parse(&matched.uri().to_string()).ok()?;
            if let Some((username, password)) = matched.raw_auth() {
                url.set_username(username).ok()?;
                url.set_password(Some(password)).ok()?;
            }
            Some(Route::Custom(url.to_string()))
        }
        Route::Builtin(_) | Route::Custom(_) => Some(route.clone()),
        _ => None,
    }
}

pub(crate) fn connect_failed(error: &reqwest::Error, is_direct: bool) -> bool {
    use std::error::Error;
    if error.is_timeout() {
        return true;
    }
    if is_direct && error.is_connect() {
        return true;
    }
    let check_io = error.is_connect() || (is_direct && error.is_request());
    let check_incomplete = is_direct && error.is_request();
    if !check_io && !check_incomplete {
        return false;
    }
    let mut current = error.source();
    while let Some(cause) = current {
        if check_io {
            if let Some(io) = cause.downcast_ref::<std::io::Error>() {
                if socket_failed(io.kind())
                    || matches!(
                        io.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::BrokenPipe
                    )
                {
                    return true;
                }
            }
        }
        if check_incomplete
            && cause
                .to_string()
                .contains("connection closed before message completed")
        {
            return true;
        }
        current = cause.source();
    }
    false
}

pub(super) fn socket_failed(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind;
    matches!(
        kind,
        ErrorKind::ConnectionRefused
            | ErrorKind::TimedOut
            | ErrorKind::AddrNotAvailable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::HostUnreachable
    )
}
