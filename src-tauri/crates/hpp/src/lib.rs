//! FreeTV Plugin Protocol host. No content providers or upstream-specific code.
pub mod capabilities;
mod content;
mod diagnostics;
mod disk_cache;
pub mod error;
mod forms;
pub mod ipc;
mod kazumi;
pub mod library;
mod library_sync;
mod downloads;
pub mod manager;
mod m3u;
pub mod media;
mod miru;
pub mod model;
mod native;
mod network;
pub mod network_policy;
pub mod proxy;
pub mod repair;
mod resolver_preferences;
mod runtime;
mod store;
mod tvbox;
mod webdav;
pub mod web_login;
pub mod wire;

pub use diagnostics::PlaybackDiagnosis;
pub use downloads::ExportSpec;
pub use error::{PluginError, Result};
pub use manager::{DetectedSiteChange, PluginInfo, PluginManager, SiteOverride};
pub use repair::{ImageDiagnosticsSummary, ImageRepairRule};

/// Installs `ring` as the default `rustls` crypto provider when both `ring` (reqwest)
/// and `aws_lc_rs` (concord-tls) are compiled in, preventing `ClientConfig::builder()` panics.
pub fn ensure_rustls_provider() {
    #[cfg(feature = "builtin-proxy")]
    {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
    }
}

/// Raises `RLIMIT_NOFILE` on Unix (e.g. macOS LaunchServices' default 256 cap).
#[cfg(unix)]
pub fn raise_nofile_limit() {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid, aligned `libc::rlimit` for the duration of the syscall.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return;
    }
    // Step down because macOS XNU can reject values above `OPEN_MAX` / `kern.maxfilesperproc`.
    for candidate in [65_536 as libc::rlim_t, 16_384, 10_240, 4_096, 1_024] {
        let target = lim.rlim_max.min(candidate);
        if target <= lim.rlim_cur {
            break;
        }
        let next = libc::rlimit {
            rlim_cur: target,
            rlim_max: lim.rlim_max,
        };
        // SAFETY: `next` is a valid `libc::rlimit` with `rlim_cur <= rlim_max`.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &next) } == 0 {
            break;
        }
    }
}

#[cfg(not(unix))]
pub fn raise_nofile_limit() {}
