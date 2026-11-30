//! The Client payload the Admin serves for Client Update (ADR-0094).
//!
//! The Client Guard downloads the signed Client installer and its signature
//! from the Admin and verifies it itself, so serving them needs no trust in
//! this process. The payload is two files in one directory.
//!
//! The directory is `client-update` next to the Admin executable, where the
//! release Admin installer places it (`tauri.client-update.conf.json`, staged
//! by `scripts/stage-client-payload.ts`). `OPENPISO_CLIENT_PAYLOAD_DIR`
//! replaces it for tests.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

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

/// The Client version this Admin offers: the version read from the installer
/// it carries, and only when that is the Admin's own (one workspace version).
/// `None` when the payload is missing, incomplete, unreadable or another
/// version, so a packaging mistake never makes PCs reinstall. Blocking file IO.
pub fn carried_version() -> Option<&'static str> {
    payload_file(SIGNATURE_FILE)?;
    let own = env!("CARGO_PKG_VERSION");
    (installer_version(&payload_file(INSTALLER_FILE)?)? == own).then_some(own)
}

/// The `ProductVersion` string of a Windows installer, which Tauri's NSIS
/// template sets to the app version. Reads only the PE headers and the
/// `.rsrc` section, so the multi-megabyte archive after them is never read.
fn installer_version(path: &Path) -> Option<String> {
    const MAX_RSRC: u32 = 1 << 20;
    let mut file = File::open(path).ok()?;
    let mut head = Vec::new();
    file.by_ref().take(4096).read_to_end(&mut head).ok()?;
    let u16_at = |at: usize| Some(u16::from_le_bytes(head.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?));

    let pe = usize::try_from(u32_at(0x3c)?).ok()?;
    if head.get(..2)? != b"MZ" || head.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let sections = pe + 24 + usize::from(u16_at(pe + 20)?);
    let rsrc = (0..usize::from(u16_at(pe + 6)?))
        .map(|index| sections + index * 40)
        .find(|&at| head.get(at..at + 8) == Some(b".rsrc\0\0\0"))?;
    let (size, offset) = (u32_at(rsrc + 16)?, u32_at(rsrc + 20)?);
    if size > MAX_RSRC {
        return None;
    }

    let mut bytes = vec![0; usize::try_from(size).ok()?];
    file.seek(SeekFrom::Start(offset.into())).ok()?;
    file.read_exact(&mut bytes).ok()?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    // A version String entry: the key, NUL padding to a 4-byte boundary, then
    // the NUL-terminated value.
    let key: Vec<u16> = "ProductVersion\0".encode_utf16().collect();
    let after_key = units.windows(key.len()).position(|w| w == key)? + key.len();
    let value: Vec<u16> = units[after_key..]
        .iter()
        .skip_while(|&&unit| unit == 0)
        .take_while(|&&unit| unit != 0)
        .copied()
        .collect();
    String::from_utf16(&value).ok().filter(|v| !v.is_empty())
}
