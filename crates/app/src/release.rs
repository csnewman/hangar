//! Which release a Hangar the app made runs, against the latest published.

use hangar_proxmox::hangar;

/// The latest published release's version, as its image's label says.
pub fn latest() -> std::io::Result<String> {
    hangar::release_version(&format!("{}:latest", hangar::RELEASE_ISO_IMAGE))
}

/// The build in a server's description of itself ("hangar-server 0.44"),
/// which names the program first.
pub fn build_of(server: &str) -> &str {
    server.rsplit(' ').next().unwrap_or(server)
}

/// A version as it is shown: its first twelve characters, a commit's
/// short hash.
pub fn short(v: &str) -> String {
    v.chars().take(12).collect()
}

/// Whether the latest release is another than the build a server runs:
/// either may name a commit in full and the other shortened.
pub fn outdated(runs: &str, latest: &str) -> bool {
    !latest.starts_with(runs) && !runs.starts_with(latest)
}
