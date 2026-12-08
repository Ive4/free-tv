# Torrent Player Rust engine

The core, discovery, metainfo, storage, types, and wire crates come from Torrent Player v2.7.2 at commit `88b57e520af71564763d824644d8ee0f006d7423`. This copy includes the production source and manifests for those crates.

[Upstream source](https://github.com/karmugilen/torrent-player/tree/v2.7.2/engine-rs)

FreeTV adds destination checks to peer, tracker and DHT traffic, a configured HTTP client for web seeds, and an early metadata size check. The DHT hook uses the vendored mainline 8.0.1 crate under its MIT license.
