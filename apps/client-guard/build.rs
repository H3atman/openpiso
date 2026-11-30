// The Client Update release public key (ADR-0094), compiled in so there is no
// runtime switch that can skip verification. It is the Admin's updater key
// from its tauri.conf.json; `OPENPISO_UPDATE_PUBKEY` replaces it at build time
// only, for the CI smoke job that has no release private key.
fn embed_update_pubkey() {
    const CONFIG: &str = "../admin/src-tauri/tauri.conf.json";
    println!("cargo:rerun-if-env-changed=OPENPISO_UPDATE_PUBKEY");
    println!("cargo:rerun-if-changed={CONFIG}");
    let pubkey = std::env::var("OPENPISO_UPDATE_PUBKEY")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            let config = std::fs::read_to_string(CONFIG).ok()?;
            let rest = config.split("\"pubkey\"").nth(1)?;
            let value = rest.split('"').nth(1)?;
            Some(value.to_owned())
        })
        .unwrap_or_else(|| panic!("no update public key in {CONFIG} or OPENPISO_UPDATE_PUBKEY"));
    println!("cargo:rustc-env=OPENPISO_UPDATE_PUBKEY={}", pubkey.trim());
}

// Link the VC runtime statically on Windows MSVC: a clean Windows install has
// no VCRUNTIME140.dll, and a SYSTEM service cannot ask the user to install the
// redistributable. Same link args as tauri-build / the `static_vcruntime` crate;
// the UCRT stays dynamic because it ships with Windows 10.
// Reads CARGO_CFG_* (the target), not `cfg!` (the host), so cross-builds work.
fn main() {
    embed_update_pubkey();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }
    for arg in [
        "/NODEFAULTLIB:libvcruntimed.lib",
        "/NODEFAULTLIB:vcruntime.lib",
        "/NODEFAULTLIB:vcruntimed.lib",
        "/NODEFAULTLIB:libcmtd.lib",
        "/NODEFAULTLIB:msvcrt.lib",
        "/NODEFAULTLIB:msvcrtd.lib",
        "/NODEFAULTLIB:libucrt.lib",
        "/NODEFAULTLIB:libucrtd.lib",
        "/DEFAULTLIB:libcmt.lib",
        "/DEFAULTLIB:libvcruntime.lib",
        "/DEFAULTLIB:ucrt.lib",
    ] {
        println!("cargo:rustc-link-arg={arg}");
    }
}
