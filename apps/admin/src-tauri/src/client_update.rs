//! The Client payload the Admin serves for Client Update (ADR-0094).
//!
//! The Client Guard downloads the signed Client installer and its signature
//! from the Admin and verifies it itself, so serving them needs no trust in
//! this process. The payload is two files in one directory.
//!
//! Tracer: the directory is `OPENPISO_CLIENT_PAYLOAD_DIR`, or `client-update`
//! next to the Admin executable. Bundling it into the Admin installer replaces
//! this lookup.

use std::path::PathBuf;

pub const INSTALLER_FILE: &str = "client-setup.exe";
pub const SIGNATURE_FILE: &str = "client-setup.exe.sig";

fn payload_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("OPENPISO_CLIENT_PAYLOAD_DIR") {
        return Some(PathBuf::from(dir));
    }
    Some(
        std::env::current_exe()
            .ok()?
            .parent()?
            .join("client-update"),
    )
}

/// The path of one payload file, when this Admin carries a Client.
pub fn payload_file(name: &str) -> Option<PathBuf> {
    Some(payload_dir()?.join(name)).filter(|path| path.is_file())
}

/// The Client version this Admin carries, which is its own: one workspace
/// version. `None` when there is no payload to serve.
pub fn carried_version() -> Option<&'static str> {
    (payload_file(INSTALLER_FILE).is_some() && payload_file(SIGNATURE_FILE).is_some())
        .then_some(env!("CARGO_PKG_VERSION"))
}
