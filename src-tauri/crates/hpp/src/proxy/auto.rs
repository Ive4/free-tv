use super::Route;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use url::Url;

const MAX_ROUTES: usize = 64;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRoutes {
    proxy_key: String,
    routes: Vec<(String, bool)>,
}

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
    path: Option<PathBuf>,
    loaded_generation: u64,
    persisted_key: String,
    persisted: VecDeque<(String, bool)>,
}

impl Default for Routes {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            revision: 0,
            sequence: 0,
            recent: VecDeque::new(),
            path: None,
            loaded_generation: super::generation(),
            persisted_key: String::new(),
            persisted: VecDeque::new(),
        }
    }
}

impl Routes {
    pub(crate) fn open(path: PathBuf) -> Self {
        let mut routes = Self {
            path: Some(path.clone()),
            ..Default::default()
        };
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(saved) = serde_json::from_slice::<PersistedRoutes>(&bytes) {
                routes.persisted_key = saved.proxy_key;
                routes.persisted = saved.routes.into_iter().take(MAX_ROUTES).collect();
            }
        }
        routes
    }

    pub(crate) fn fingerprint(&self) -> String {
        format!("{}:{}", self.id, self.revision)
    }

    pub(crate) fn known(&self, origin: &str, generation: u64, proxy_key: &str) -> Option<bool> {
        self.recent
            .iter()
            .find(|(site, version, _, _)| site == origin && *version == generation)
            .map(|(_, _, _, proxy)| *proxy)
            .or_else(|| {
                (generation == self.loaded_generation && self.persisted_key == proxy_key)
                    .then(|| {
                        self.persisted
                            .iter()
                            .find(|(site, _)| site == origin)
                            .map(|(_, proxy)| *proxy)
                    })
                    .flatten()
            })
    }

    pub(crate) fn start(&mut self, origin: &str, generation: u64, proxy_key: &str) -> (u64, bool) {
        self.sequence = self.sequence.wrapping_add(1);
        let proxy = self.known(origin, generation, proxy_key).unwrap_or(false);
        (self.sequence, proxy)
    }

    pub(crate) fn remember(
        &mut self,
        origin: String,
        generation: u64,
        sequence: u64,
        proxy: bool,
        proxy_key: &str,
    ) {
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
            .push_front((origin.clone(), generation, sequence, proxy));
        self.recent.truncate(MAX_ROUTES);

        if let Some(path) = self.path.as_ref() {
            let key_changed = self.persisted_key != proxy_key;
            let unchanged = !key_changed
                && self
                    .persisted
                    .iter()
                    .find(|(site, _)| site == &origin)
                    .is_some_and(|(_, saved_proxy)| *saved_proxy == proxy);
            if !unchanged {
                if key_changed {
                    self.persisted.clear();
                    self.persisted_key = proxy_key.to_owned();
                } else {
                    self.persisted.retain(|(site, _)| site != &origin);
                }
                self.persisted.push_front((origin, proxy));
                self.persisted.truncate(MAX_ROUTES);
                let payload = PersistedRoutes {
                    proxy_key: self.persisted_key.clone(),
                    routes: self.persisted.iter().cloned().collect(),
                };
                if let Ok(encoded) = serde_json::to_vec(&payload) {
                    let _ = crate::store::atomic_write(path, &encoded);
                }
            }
        }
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
