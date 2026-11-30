//! Client Update (ADR-0094): bring the installed Client to the version the
//! Admin names, by running the signed Client installer the Admin serves.
//!
//! The order is the safety property. Everything that can fail without cost
//! (download, signature check, staging the Update Cover) happens before the
//! Client is touched; a failure there leaves the running Client alone. Only
//! after the cover is up, and the Admin still names the version when asked
//! once more, does the Guard stop the Client and run the installer.
//! The installer replaces this very Guard, so the installer and the cover are
//! separate processes that do not depend on the service staying alive.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::{poll, relauncher, update_cover};

/// The release public key, compiled in by `build.rs`. Still wrapped in the
/// base64 envelope Tauri uses for key files. There is no runtime override.
const PUBLIC_KEY: &str = env!("OPENPISO_UPDATE_PUBKEY");

const INSTALLER_PATH: &str = "/api/client-update/installer";
const SIGNATURE_PATH: &str = "/api/client-update/installer.sig";

const MAX_INSTALLER_BYTES: usize = 256 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: usize = 8 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the Update Cover gets to paint before the Client is stopped.
const COVER_PAINT_WAIT: Duration = Duration::from_secs(2);

/// Set while this Guard is deliberately stopping and replacing the Client. The
/// guard loop reads it so the Client's exit is neither a Tamper Kill nor a
/// reason to relaunch it (ADR-0048, ADR-0094).
static CLIENT_UPDATING: AtomicBool = AtomicBool::new(false);

pub fn in_progress() -> bool {
    CLIENT_UPDATING.load(Ordering::SeqCst)
}

/// How long the installed Client gets to disappear after it is stopped. The
/// installer silently skips a file something still holds open, so it must not
/// start while the Client image is still alive.
const CLIENT_EXIT_WAIT: Duration = Duration::from_secs(10);
const CLIENT_EXIT_POLL: Duration = Duration::from_millis(250);

/// Whether the Admin's named version calls for an update: this Guard is on a
/// different version, or the Client has not reported exactly the named one
/// (unknown counts as different). The installer can replace the Guard yet
/// leave the Client image behind, so the Guard's version alone is not proof.
pub fn is_needed(named_version: &str, client_version: Option<&str>) -> bool {
    named_version != env!("CARGO_PKG_VERSION") || client_version != Some(named_version)
}

/// Written just before the Client is stopped, so the attempt outlives the
/// Guard the installer replaces. Cleared once the PC is on the named version.
#[derive(Debug, Serialize, Deserialize)]
struct AttemptRecord {
    named_version: String,
    unix_seconds: u64,
    /// Attempts at `named_version` during the boot that began at
    /// `boot_unix_seconds`. A record without them reads as one attempt from
    /// another boot.
    #[serde(default)]
    attempts: u32,
    #[serde(default)]
    boot_unix_seconds: u64,
}

impl AttemptRecord {
    /// A record from the future (the clock went backwards) is not young, so it
    /// cannot hold anything back forever.
    fn younger_than(&self, window: Duration) -> bool {
        unix_seconds()
            .checked_sub(self.unix_seconds)
            .is_some_and(|age| age < window.as_secs())
    }
}

/// Attempts at one named version within one boot before the Guard stops
/// retrying it, until the named version changes or the PC reboots. Bounds
/// the case where the installer and the named version disagree.
pub const MAX_ATTEMPTS_PER_BOOT: u32 = 3;

/// Two boot times this close apart are the same boot: the estimate moves with
/// clock adjustments.
const SAME_BOOT_SLACK_SECONDS: u64 = 120;

/// The staging folder, `$INSTDIR\update`: the installer, the Update Cover
/// executable, the attempt record and the `client-up` marker live here.
///
/// It inherits the install directory's ACL, which under Program Files lets
/// only SYSTEM, administrators and TrustedInstaller write. So a standard user
/// can neither pre-plant the folder or a file in it nor touch what the Guard
/// stages, and the installer the Guard runs is the bytes it verified. Anyone
/// who can write here can already replace the Guard's own executable, so the
/// folder adds no new way to run code as SYSTEM. The NSIS installer writes only
/// its own files, so it leaves this folder alone while running from it.
pub fn staging_dir() -> Result<PathBuf, String> {
    Ok(relauncher::install_dir()?.join("update"))
}

fn attempt_path() -> Result<PathBuf, String> {
    Ok(staging_dir()?.join("attempt.json"))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// When this boot began, in Unix seconds, from the system uptime.
#[cfg(windows)]
fn boot_unix_seconds() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }
    // SAFETY: GetTickCount64 takes no arguments and cannot fail.
    let uptime_seconds = unsafe { GetTickCount64() } / 1000;
    unix_seconds().saturating_sub(uptime_seconds)
}

#[cfg(not(windows))]
fn boot_unix_seconds() -> u64 {
    0
}

fn same_boot(record: &AttemptRecord) -> bool {
    record.boot_unix_seconds.abs_diff(boot_unix_seconds()) <= SAME_BOOT_SLACK_SECONDS
}

/// The last attempt, at any version. A missing or unreadable record reads as
/// no record.
fn last_attempt() -> Option<AttemptRecord> {
    let raw = fs::read_to_string(attempt_path().ok()?).ok()?;
    serde_json::from_str(&raw).ok()
}

/// The last attempt at `named_version`; one for another version reads as no
/// record.
fn attempt_for(named_version: &str) -> Option<AttemptRecord> {
    last_attempt().filter(|record| record.named_version == named_version)
}

/// Whether an attempt was recorded less than `window` ago, at any version. A
/// Guard that starts while this holds was most likely started by that
/// attempt's installer, which leaves the Client stopped.
pub fn attempted_within(window: Duration) -> bool {
    last_attempt().is_some_and(|record| record.younger_than(window))
}

/// Whether an attempt at `named_version` was recorded at all.
pub fn attempt_recorded(named_version: &str) -> bool {
    attempt_for(named_version).is_some()
}

/// Why no attempt at a named version may start now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The last attempt is younger than the retry hold.
    Cooling,
    /// `MAX_ATTEMPTS_PER_BOOT` attempts this boot did not take.
    GivenUp,
}

/// Whether the attempt record holds back an attempt at `named_version`. A
/// record from the future (the clock went backwards) is not recent, so it
/// cannot block an update forever.
pub fn hold(named_version: &str, cooldown: Duration) -> Option<Hold> {
    let record = attempt_for(named_version)?;
    if same_boot(&record) && record.attempts >= MAX_ATTEMPTS_PER_BOOT {
        return Some(Hold::GivenUp);
    }
    record.younger_than(cooldown).then_some(Hold::Cooling)
}

/// Forget the attempt record: the PC is on the named version, so an old
/// attempt must never hold back a later wanted update.
pub fn clear_attempt() {
    if let Ok(path) = attempt_path() {
        if path.exists() {
            match fs::remove_file(&path) {
                Ok(()) => info!(
                    target: "openpiso_client_guard::update",
                    "Client Update: the Client is on the named version; attempt record cleared"
                ),
                Err(error) => warn!(
                    target: "openpiso_client_guard::update",
                    %error,
                    "Client Update: could not clear the attempt record"
                ),
            }
        }
    }
}

/// Count one attempt at `named_version` in this boot's durable record.
fn record_attempt(named_version: &str) -> Result<(), String> {
    let attempts = attempt_for(named_version)
        .filter(same_boot)
        .map_or(1, |record| record.attempts.saturating_add(1));
    let record = AttemptRecord {
        named_version: named_version.to_owned(),
        unix_seconds: unix_seconds(),
        attempts,
        boot_unix_seconds: boot_unix_seconds(),
    };
    let json = serde_json::to_string(&record).map_err(|error| error.to_string())?;
    // A download can fail before `apply` creates the folder.
    let dir = staging_dir()?;
    fs::create_dir_all(&dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    fs::write(attempt_path()?, json).map_err(|error| format!("write attempt record: {error}"))
}

/// How one Client Update ended without an error.
#[derive(Debug)]
pub enum Outcome {
    /// The installer finished; in practice the service is replaced first.
    Installed,
    /// The Admin stopped naming the version before the Client was stopped (a
    /// coin or sign-in landed after the poll). Nothing was touched, nothing
    /// was recorded, and no retry hold applies.
    StoodDown,
}

/// Run one Client Update against the Admin at `admin_url`. `still_named` asks
/// the Admin once more, after the Update Cover is up and before the Client is
/// stopped, whether it still names `named_version`; `false` (including no
/// answer) stands the update down. Every `Err` leaves the Client running or,
/// once it was stopped, lets the level-triggered relaunch bring it back.
///
/// Every `Err` counts as an attempt in the durable record, so a payload that
/// never downloads or verifies stops after `MAX_ATTEMPTS_PER_BOOT`. A stand-down
/// does not count. The Client is never stopped unless the attempt is on disk.
pub fn apply(
    admin_url: &str,
    named_version: &str,
    still_named: impl FnOnce() -> bool,
) -> Result<Outcome, String> {
    let installer_path = match stage_and_cover(admin_url, named_version) {
        Ok(path) => path,
        Err(error) => {
            return Err(match record_attempt(named_version) {
                Ok(()) => error,
                Err(record_error) => format!("{error}; also {record_error}"),
            });
        }
    };

    // A coin or sign-in may have landed since the poll that named this version.
    if !still_named() {
        info!(
            target: "openpiso_client_guard::update",
            named_version,
            "Client Update: the Admin no longer names this version; standing down"
        );
        // The Client never stopped, so its lock is already up.
        close_cover();
        return Ok(Outcome::StoodDown);
    }

    // An attempt that cannot be counted could repeat without limit.
    if let Err(error) = record_attempt(named_version) {
        close_cover();
        return Err(format!("{error}; standing down before stopping the Client"));
    }

    CLIENT_UPDATING.store(true, Ordering::SeqCst);
    let result = stop_client_and_install(&installer_path);
    CLIENT_UPDATING.store(false, Ordering::SeqCst);
    result
}

/// Close the Update Cover early: the Client was never stopped.
fn close_cover() {
    let written = staging_dir().and_then(|dir| {
        fs::write(dir.join(update_cover::CLIENT_UP_MARKER), b"").map_err(|error| error.to_string())
    });
    if let Err(error) = written {
        warn!(target: "openpiso_client_guard::update", %error, "Client Update: could not signal the cover to close");
    }
}

/// Download, verify and stage the installer, then raise the Update Cover and
/// confirm it is still up after it had time to paint. Returns the staged
/// installer. Nothing here touches the Client.
fn stage_and_cover(admin_url: &str, named_version: &str) -> Result<PathBuf, String> {
    let (host, port) =
        poll::parse_base_url(admin_url).ok_or_else(|| "unusable Admin URL".to_owned())?;
    info!(
        target: "openpiso_client_guard::update",
        named_version,
        own_version = env!("CARGO_PKG_VERSION"),
        "Client Update: Admin names a different version; downloading"
    );

    let installer = http_get(&host, port, INSTALLER_PATH, MAX_INSTALLER_BYTES)?;
    let signature = http_get(&host, port, SIGNATURE_PATH, MAX_SIGNATURE_BYTES)?;
    info!(
        target: "openpiso_client_guard::update",
        installer_bytes = installer.len(),
        "Client Update: downloaded installer and signature"
    );

    verify(&installer, &signature)?;
    info!(target: "openpiso_client_guard::update", "Client Update: signature verified");

    let dir = staging_dir()?;
    fs::create_dir_all(&dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    let installer_path = dir.join("openpiso-client-update-setup.exe");
    fs::write(&installer_path, &installer)
        .map_err(|error| format!("write {}: {error}", installer_path.display()))?;

    // The cover runs from a copy of the Guard's image, not the image itself,
    // so the installer can replace the Guard underneath it.
    let cover_path = dir.join("openpiso-update-cover.exe");
    let own_path = std::env::current_exe().map_err(|error| error.to_string())?;
    fs::copy(&own_path, &cover_path)
        .map_err(|error| format!("copy cover to {}: {error}", cover_path.display()))?;
    // Only a Client that connects after this point can end the cover. A
    // marker left behind would close the new cover at once.
    let marker = dir.join(update_cover::CLIENT_UP_MARKER);
    match fs::remove_file(&marker) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("remove {}: {error}", marker.display())),
    }
    let cover = relauncher::launch_in_user_session(
        &cover_path,
        &format!("\"{}\" --update-cover", cover_path.display()),
    )?;
    info!(target: "openpiso_client_guard::update", "Client Update: Update Cover started");
    std::thread::sleep(COVER_PAINT_WAIT);

    // The cover exits at once if it cannot create its window, and otherwise
    // stays until the new Client is up. So a cover still alive after the wait
    // is one whose window exists; anything else leaves the Client alone.
    match cover.is_running() {
        Ok(true) => {}
        Ok(false) => {
            return Err("the Update Cover is not up; the Client is left running".to_owned());
        }
        Err(error) => {
            close_cover();
            return Err(format!("could not check the Update Cover: {error}"));
        }
    }
    info!(target: "openpiso_client_guard::update", "Client Update: Update Cover is up");
    Ok(installer_path)
}

fn stop_client_and_install(installer_path: &Path) -> Result<Outcome, String> {
    info!(target: "openpiso_client_guard::update", "Client Update: stopping the Client");
    stop_client();
    wait_for_client_exit();

    info!(target: "openpiso_client_guard::update", "Client Update: running the installer");
    let status = run_installer(installer_path)?;
    if !status.success() {
        error!(
            target: "openpiso_client_guard::update",
            ?status,
            "Client Update: installer failed"
        );
        return Err(format!("installer exited with {status}"));
    }
    info!(target: "openpiso_client_guard::update", "Client Update: installer finished");
    Ok(Outcome::Installed)
}

/// End the Client process. `CLIENT_UPDATING` is already set, so the guard loop
/// accepts the pipe drop instead of classifying it.
#[cfg(windows)]
fn stop_client() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", relauncher::CLIENT_EXE])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

#[cfg(not(windows))]
fn stop_client() {}

/// Wait until no Client process exists, then carry on either way: a Client
/// that will not die is the installer's problem to report, not a reason to
/// leave the PC on the old version.
fn wait_for_client_exit() {
    let started = Instant::now();
    while client_running() && started.elapsed() < CLIENT_EXIT_WAIT {
        std::thread::sleep(CLIENT_EXIT_POLL);
    }
    info!(
        target: "openpiso_client_guard::update",
        waited_ms = started.elapsed().as_millis() as u64,
        still_running = client_running(),
        "Client Update: waited for the Client to exit"
    );
}

/// Whether any process image is named `openpiso-client.exe`, by process
/// snapshot. A failed snapshot reads as "not running" so it cannot stall the
/// update.
#[cfg(windows)]
fn client_running() -> bool {
    type Handle = isize;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: Handle = -1;

    #[repr(C)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        process_id: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_process_id: u32,
        base_priority: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    // SAFETY: `entry` is a zeroed, correctly sized `PROCESSENTRY32W` whose
    // `size` is set as the API requires, and the snapshot handle is closed
    // before returning.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more && !found {
            let length = entry
                .exe_file
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.exe_file.len());
            found = String::from_utf16_lossy(&entry.exe_file[..length])
                .eq_ignore_ascii_case(relauncher::CLIENT_EXE);
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(not(windows))]
fn client_running() -> bool {
    false
}

/// Run the installer silently as a child that outlives this service. Windows
/// does not end a process's children when it exits, and the service control
/// manager stops only the service process; the new process group and absent
/// console keep the installer clear of any console control events.
#[cfg(windows)]
fn run_installer(path: &Path) -> Result<std::process::ExitStatus, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(path)
        .arg("/S")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .status()
        .map_err(|error| format!("run installer: {error}"))
}

#[cfg(not(windows))]
fn run_installer(_path: &Path) -> Result<std::process::ExitStatus, String> {
    Err("Client Update installs only on Windows".to_owned())
}

/// Check the installer against the compiled-in release key. `signature` is
/// the `.sig` Tauri writes: a minisign signature file, base64-wrapped.
fn verify(installer: &[u8], signature: &[u8]) -> Result<(), String> {
    let signature_text = unwrap_base64_text(signature)?;
    let signature = Signature::decode(&signature_text)
        .map_err(|error| format!("malformed signature: {error}"))?;
    let key_text = unwrap_base64_text(PUBLIC_KEY.as_bytes())?;
    let key =
        PublicKey::decode(&key_text).map_err(|error| format!("malformed public key: {error}"))?;
    // Tauri signs prehashed, which `minisign-verify` accepts alongside legacy.
    key.verify(installer, &signature, true)
        .map_err(|error| format!("signature does not verify: {error}"))
}

fn unwrap_base64_text(wrapped: &[u8]) -> Result<String, String> {
    let bytes = base64_decode(wrapped).ok_or_else(|| "not valid base64".to_owned())?;
    String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_owned())
}

/// Standard-alphabet base64 with padding; whitespace is ignored. Hand-written
/// because the only two inputs are a key file and a signature file, and the
/// Guard takes no dependency for that (see the Cargo.toml comment).
fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len() / 4 * 3);
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    let mut padding = 0_usize;
    for &byte in input {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        };
        if padding > 0 {
            return None;
        }
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    (padding <= 2).then_some(output)
}

/// `GET path` over plain HTTP/1.1, returning the body of a `200` whose
/// `Content-Length` matches what arrived. Anything else is an error: a
/// truncated or oversized download must never reach the signature check as if
/// it were the file.
fn http_get(host: &str, port: u16, path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect((host, port))
        .map_err(|error| format!("connect {host}:{port}: {error}"))?;
    stream
        .set_read_timeout(Some(DOWNLOAD_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(DOWNLOAD_TIMEOUT)))
        .map_err(|error| error.to_string())?;
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("send {path}: {error}"))?;

    // Headers are small; the body is bounded by `max_bytes` while reading.
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        let read = stream
            .read(&mut chunk)
            .map_err(|error| format!("read {path}: {error}"))?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read]);
        if raw.len() > max_bytes + 8 * 1024 {
            return Err(format!("{path}: response too large"));
        }
    }

    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| format!("{path}: no response headers"))?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = &raw[split + 4..];
    let mut lines = head.lines();
    if !lines.next().is_some_and(|status| status.contains(" 200")) {
        return Err(format!(
            "{path}: {}",
            head.lines().next().unwrap_or("no status")
        ));
    }
    let declared: usize = lines
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .ok_or_else(|| format!("{path}: no Content-Length"))?;
    if declared != body.len() || body.len() > max_bytes {
        return Err(format!(
            "{path}: body is {} bytes, header said {declared}",
            body.len()
        ));
    }
    Ok(body.to_vec())
}
