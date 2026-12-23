//! The Client payload the Admin serves for Client Update (ADR-0095).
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
use std::sync::OnceLock;

use openpiso_core::guard::is_valid_client_version;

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

/// The Client version this Admin offers: the version of the installer it
/// carries, which a release that changed nothing in the Client keeps from an
/// earlier release. `None` when the payload is missing, incomplete, unreadable
/// or newer than this Admin (no correct release carries that), so a packaging
/// mistake never makes PCs reinstall.
///
/// Only the Admin installer writes the payload, so it is read once. Under
/// `OPENPISO_CLIENT_PAYLOAD_DIR` it is read on every call, because tests swap
/// it while the Admin runs. Blocking file IO.
pub fn carried_version() -> Option<String> {
    static CARRIED: OnceLock<Option<String>> = OnceLock::new();
    let read = || carried_version_in(&payload_dir()?, env!("CARGO_PKG_VERSION"));
    if std::env::var_os("OPENPISO_CLIENT_PAYLOAD_DIR").is_some() {
        return read();
    }
    CARRIED.get_or_init(read).clone()
}

/// The Client version PCs should run: the carried one, or this Admin's own
/// when it carries none. Blocking file IO, as [`carried_version`].
pub fn expected_version() -> String {
    carried_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

fn carried_version_in(dir: &Path, own: &str) -> Option<String> {
    let file = |name: &str| Some(dir.join(name)).filter(|path| path.is_file());
    file(SIGNATURE_FILE)?;
    let carried = installer_version(&file(INSTALLER_FILE)?)?;
    if !is_valid_client_version(&carried) {
        return None;
    }
    let newer = semver::Version::parse(&carried).ok()? > semver::Version::parse(own).ok()?;
    (!newer).then_some(carried)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The smallest PE whose `.rsrc` holds a `ProductVersion` string, as
    /// Tauri's NSIS template writes it (`scripts/verify/fake-client-installer.ts`).
    fn write_installer(dir: &Path, version: &str) {
        let utf16 = |text: &str| -> Vec<u8> {
            format!("{text}\0")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect()
        };
        let mut rsrc = vec![0; 6];
        rsrc.extend(utf16("ProductVersion"));
        rsrc.extend([0; 2]);
        rsrc.extend(utf16(version));
        rsrc.extend([0; 16]);
        let (pe, raw) = (0x40, 0x200);
        let mut file = vec![0; raw];
        file[..2].copy_from_slice(b"MZ");
        file[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        file[pe..pe + 4].copy_from_slice(b"PE\0\0");
        file[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        let section = pe + 24;
        file[section..section + 5].copy_from_slice(b".rsrc");
        file[section + 16..section + 20].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
        file[section + 20..section + 24].copy_from_slice(&(raw as u32).to_le_bytes());
        file.extend(rsrc);
        std::fs::write(dir.join(INSTALLER_FILE), file).expect("installer");
    }

    fn payload(version: &str, signed: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("payload dir");
        write_installer(dir.path(), version);
        if signed {
            std::fs::write(dir.path().join(SIGNATURE_FILE), "sig").expect("signature");
        }
        dir
    }

    #[test]
    fn names_a_carried_client_of_the_admins_own_version() {
        let dir = payload("0.12.17", true);
        assert_eq!(
            carried_version_in(dir.path(), "0.12.17").as_deref(),
            Some("0.12.17")
        );
    }

    #[test]
    fn names_a_carried_client_older_than_the_admin() {
        let dir = payload("0.12.14", true);
        assert_eq!(
            carried_version_in(dir.path(), "0.12.17").as_deref(),
            Some("0.12.14")
        );
    }

    #[test]
    fn names_nothing_for_a_carried_client_newer_than_the_admin() {
        for newer in ["0.12.18", "0.13.0", "1.0.0"] {
            let dir = payload(newer, true);
            assert_eq!(carried_version_in(dir.path(), "0.12.17"), None, "{newer}");
        }
    }

    #[test]
    fn names_nothing_without_a_signature_or_with_an_invalid_version() {
        let unsigned = payload("0.12.17", false);
        assert_eq!(carried_version_in(unsigned.path(), "0.12.17"), None);
        for invalid in ["0.12.x", "0.12.17 beta", "zero"] {
            let dir = payload(invalid, true);
            assert_eq!(carried_version_in(dir.path(), "0.12.17"), None, "{invalid}");
        }
        let empty = tempfile::tempdir().expect("empty dir");
        assert_eq!(carried_version_in(empty.path(), "0.12.17"), None);
    }
}
