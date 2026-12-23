//! Build script for bundling ripgrep for the xai-grok-tools crate.
//!
//! - If `GROK_TOOLS_BUNDLE_RG_PATH` is set, always bundle it
//! - Otherwise, only bundle in release builds
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const RG_VER: &str = "15.0.0";
const BFS_VER: &str = "4.1";
const UGREP_VER: &str = "7.7.0";
const FD_VER: &str = "10.4.2";
// fd stopped publishing x86_64-apple-darwin assets after 10.3.0.
const FD_VER_MACOS_X64: &str = "10.3.0";

/// Pinned SHA-256 of each `(version, triple)` fd release tarball we embed.
const FD_TARBALL_SHA256: &[(&str, &str, &str)] = &[
    (
        "10.4.2",
        "x86_64-unknown-linux-musl",
        "e3257d48e29a6be965187dbd24ce9af564e0fe67b3e73c9bdcd180f4ec11bdde",
    ),
    (
        "10.4.2",
        "aarch64-unknown-linux-musl",
        "f32d3657473fba74e2600babc8db0b93420d51169223b7e8143b2ed55d8fd9e8",
    ),
    (
        "10.4.2",
        "aarch64-apple-darwin",
        "623dc0afc81b92e4d4606b380d7bc91916ba7b97814263e554d50923a39e480a",
    ),
    (
        "10.3.0",
        "x86_64-apple-darwin",
        "50d30f13fe3d5914b14c4fff5abcbd4d0cdab4b855970a6956f4f006c17117a3",
    ),
];

/// Pinned SHA-256 of each `(version, triple)` ripgrep release tarball we embed.
const RG_TARBALL_SHA256: &[(&str, &str, &str)] = &[
    (
        "15.0.0",
        "x86_64-unknown-linux-musl",
        "253ad0fd5fef0d64cba56c70dccdacc1916d4ed70ad057cc525fcdb0c3bbd2a7",
    ),
    (
        "15.0.0",
        "aarch64-unknown-linux-gnu",
        "15f8cc2fab12d88491c54d49f38589922a9d6a7353c29b0a0856727bcdf80754",
    ),
    (
        "15.0.0",
        "aarch64-apple-darwin",
        "98bb2e61e7277ba0ea72d2ae2592497fd8d2940934a16b122448d302a6637e3b",
    ),
    (
        "15.0.0",
        "x86_64-apple-darwin",
        "44128c733d127ddbda461e01225a68b5f9997cfe7635242a797f645ca674a71a",
    ),
];

/// Checks a downloaded tarball against its pin before it is unpacked. The pin
/// is what keeps a compromised mirror or release from reaching the binary.
fn check_pinned_sha256(
    pins: &[(&str, &str, &str)],
    tool: &str,
    ver: &str,
    triple: &str,
    url: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let expected = pins
        .iter()
        .find(|(v, t, _)| *v == ver && *t == triple)
        .map(|(_, _, sha)| *sha)
        .ok_or_else(|| format!("No pinned SHA-256 for {tool} {ver} {triple}"))?;
    let actual = {
        use sha2::Digest as _;
        let mut hasher = sha2::Sha256::new();
        hasher.update(bytes);
        hex_encode(&hasher.finalize())
    };
    if actual != expected {
        return Err(format!(
            "SHA-256 mismatch for {url}:\n  expected {expected}\n  actual   {actual}"
        )
        .into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    bundle_rg()?;
    bundle_fd()?;
    bundle_search_tool("bfs", "BFS", BFS_VER)?;
    bundle_search_tool("ugrep", "UGREP", UGREP_VER)?;
    Ok(())
}

fn fetch_release(
    url: &str,
    tool: &str,
    override_env: &str,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let (url, token) = release_source(url)?;
    let out = env::temp_dir().join(format!(
        "grok-tools-fetch-{tool}-{}.tar.gz",
        std::process::id()
    ));
    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsSL",
        "--retry",
        "20",
        "--retry-delay",
        "30",
        "--retry-max-time",
        "600",
        "--retry-all-errors",
        "-o",
    ])
    .arg(&out);
    if let Some(token) = &token {
        cmd.args(["-H", &format!("Authorization: Bearer {token}")]);
    }
    cmd.arg(&url);
    let status = cmd.status().map_err(|e| {
        format!("Failed to run curl while downloading {tool}: {e}. Set {override_env} for offline builds.")
    })?;
    if !status.success() {
        let _ = fs::remove_file(&out);
        return Err(format!(
            "Failed to download {tool} from {url} ({status}). Set {override_env} for offline builds."
        )
        .into());
    }
    let bytes = fs::read(&out)?;
    let _ = fs::remove_file(&out);
    Ok(bytes)
}

fn extract_binary_from_tar_gz(
    archive_bytes: &[u8],
    want: &str,
    tool: &str,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let id = std::process::id();
    let archive = env::temp_dir().join(format!("grok-tools-{tool}-{id}.tar.gz"));
    let unpack = env::temp_dir().join(format!("grok-tools-{tool}-unpack-{id}"));
    fs::write(&archive, archive_bytes)?;
    let _ = fs::remove_dir_all(&unpack);
    fs::create_dir_all(&unpack)?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&unpack)
        .status()?;
    let _ = fs::remove_file(&archive);
    if !status.success() {
        let _ = fs::remove_dir_all(&unpack);
        return Err(format!("Failed to unpack {tool} archive with tar ({status})").into());
    }
    // Read the binary out before the unpack directory goes: `path` points inside it.
    let found = find_file(&unpack, want)
        .ok_or_else(|| format!("Could not find '{want}' in {tool} archive"))?;
    let data = fs::read(&found)?;
    let _ = fs::remove_dir_all(&unpack);
    Ok(data)
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
            return Some(path);
        }
    }
    None
}

/// With `GROK_RELEASE_MIRROR` set, a github.com release URL goes to the
/// buildhost mirror, which needs `BUILDHOST_READ_TOKEN`. CI sets both.
fn release_source(url: &str) -> Result<(String, Option<String>), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=GROK_RELEASE_MIRROR");
    let Some(mirror) = env::var("GROK_RELEASE_MIRROR")
        .ok()
        .filter(|m| !m.is_empty())
    else {
        return Ok((url.to_string(), None));
    };
    let Some(path) = url.strip_prefix("https://github.com/") else {
        return Err(
            format!("GROK_RELEASE_MIRROR is set, and {url} is not a github.com URL").into(),
        );
    };
    let token = env::var("BUILDHOST_READ_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .ok_or("GROK_RELEASE_MIRROR is set, and BUILDHOST_READ_TOKEN is empty")?;
    let mirrored = format!("{}/github.com/{path}", mirror.trim_end_matches('/'));
    println!("cargo:warning=downloading {mirrored} through the release mirror");
    Ok((mirrored, Some(token)))
}

/// Download + embed fd as an optional vendored file-search binary, mirroring the ripgrep bundling
/// (release-only or `GROK_TOOLS_BUNDLE_FD_PATH` override), plus pinned per-asset SHA-256
/// verification of the downloaded tarball.
fn bundle_fd() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=GROK_TOOLS_BUNDLE_FD_PATH");
    println!("cargo:rustc-check-cfg=cfg(bundle_fd)");

    if env::var_os("CARGO_FEATURE_PI").is_none() {
        return Ok(());
    }

    let gen_dir = PathBuf::from(env::var("OUT_DIR")?).join("bundle-fd");
    fs::create_dir_all(&gen_dir)?;

    // The consuming vendor extraction is unix-only — never bundle on
    // Windows targets, mirroring the bfs/ugrep skip.
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        return Ok(());
    }

    let path_override = env::var("GROK_TOOLS_BUNDLE_FD_PATH").ok();
    let is_release = env::var("PROFILE").as_deref() == Ok("release");
    if path_override.is_none() && !is_release {
        return Ok(());
    }

    // Per-target version: macOS x86_64 pins the last release with that asset.
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let (ver, asset_triple) = match (target_os.as_str(), target_arch.as_str()) {
        ("macos", "aarch64") => (FD_VER, "aarch64-apple-darwin"),
        ("macos", "x86_64") => (FD_VER_MACOS_X64, "x86_64-apple-darwin"),
        ("linux", "x86_64") => (FD_VER, "x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => (FD_VER, "aarch64-unknown-linux-musl"),
        _ => {
            if path_override.is_none() {
                return Err(format!(
                    "Unsupported target for fd bundling: {target_os}-{target_arch}. Set GROK_TOOLS_BUNDLE_FD_PATH to a local fd binary for offline or unsupported builds.",
                )
                .into());
            }
            (FD_VER, "override")
        }
    };

    println!("cargo:rustc-cfg=bundle_fd");
    println!("cargo:rustc-env=GROK_TOOLS_FD_VER={ver}");

    if let Some(path) = path_override {
        let dest = gen_dir.join(format!("fd-{ver}-override.bin"));
        println!("cargo:rustc-env=GROK_TOOLS_FD_TARGET=override");
        let _ = fs::remove_file(&dest);
        fs::copy(PathBuf::from(path.clone()), &dest).map_err(|e| {
            format!(
                "Failed copying GROK_TOOLS_BUNDLE_FD_PATH: {e} from path {path} to dest {}",
                dest.display()
            )
        })?;
        compress_and_pin(&dest, "FD")?;
        return Ok(());
    }

    println!("cargo:rustc-env=GROK_TOOLS_FD_TARGET={asset_triple}");
    let dest = gen_dir.join(format!("fd-{ver}-{asset_triple}.bin"));
    let _ = fs::remove_file(&dest);

    let url = format!(
        "https://github.com/sharkdp/fd/releases/download/v{ver}/fd-v{ver}-{asset_triple}.tar.gz"
    );

    let bytes: Vec<u8> = fetch_release(&url, "fd", "GROK_TOOLS_BUNDLE_FD_PATH")?;

    check_pinned_sha256(FD_TARBALL_SHA256, "fd", ver, asset_triple, &url, &bytes)?;

    let data = extract_binary_from_tar_gz(&bytes, "fd", "fd")?;
    fs::write(&dest, &data)?;

    compress_and_pin(&dest, "FD")?;
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn compress_and_pin(
    dest: &std::path::Path,
    name_uc: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = fs::read(dest)?;
    let sha = {
        use sha2::Digest as _;
        hex_encode(&sha2::Sha256::digest(&bytes))
    };

    let mut zst_path = dest.to_path_buf().into_os_string();
    zst_path.push(".zst");
    let status = Command::new("zstd")
        .args(["-19", "-q", "-f", "-o"])
        .arg(&zst_path)
        .arg(dest)
        .status()
        .map_err(|e| format!("Failed to run zstd CLI to compress {name_uc} (install zstd): {e}"))?;
    if !status.success() {
        return Err(format!("zstd CLI failed to compress {name_uc} ({status})").into());
    }

    println!("cargo:rustc-env=GROK_TOOLS_{name_uc}_SHA256={sha}");
    Ok(())
}

/// Bundle a prebuilt **static** search-tool binary (`bfs`/`ugrep`) when `GROK_TOOLS_BUNDLE_<NAME>_PATH` points at one (supplied by the release
/// pipeline). Emits `cfg(bundle_<name>)` so the crate's `include_bytes!` + self-extract engages. No auto-download (unlike ripgrep): bfs/ugrep
/// publish no prebuilt static release assets, so the release pipeline supplies the path.
fn bundle_search_tool(
    name: &str,
    name_uc: &str,
    ver: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let override_env = format!("GROK_TOOLS_BUNDLE_{name_uc}_PATH");
    println!("cargo:rerun-if-env-changed={override_env}");
    println!("cargo:rustc-check-cfg=cfg(bundle_{name})");

    // The consumer (`embedded_search_tools`) is `#[cfg(unix)]`, so embedding on a
    // Windows target is dead weight — skip (mirrors the ripgrep Windows skip).
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        return Ok(());
    }

    let Some(src) = env::var(&override_env).ok().filter(|s| !s.is_empty()) else {
        return Ok(());
    };

    let gen_dir = PathBuf::from(env::var("OUT_DIR")?).join(format!("bundle-{name}"));
    fs::create_dir_all(&gen_dir)?;
    let dest = gen_dir.join(format!("{name}-{ver}-override.bin"));
    let _ = fs::remove_file(&dest);
    fs::copy(&src, &dest)
        .map_err(|e| format!("copy {override_env} from {src} to {}: {e}", dest.display()))?;

    println!("cargo:rustc-cfg=bundle_{name}");
    println!("cargo:rustc-env=GROK_TOOLS_{name_uc}_VER={ver}");
    println!("cargo:rustc-env=GROK_TOOLS_{name_uc}_TARGET=override");
    compress_and_pin(&dest, name_uc)?;
    Ok(())
}

/// Download + embed ripgrep. Unchanged behavior; split out of `main` so the new
/// search-tool bundling runs regardless of ripgrep's early returns.
fn bundle_rg() -> Result<(), Box<dyn std::error::Error>> {
    // Only bundle in release builds to avoid slowing down cargo check.
    println!("cargo:rerun-if-env-changed=GROK_TOOLS_BUNDLE_RG_PATH");
    println!("cargo:rustc-check-cfg=cfg(bundle_rg)");

    let gen_dir = PathBuf::from(env::var("OUT_DIR")?).join("bundle-rg");
    fs::create_dir_all(&gen_dir)?;

    // Decide whether to bundle: path override OR release build
    let path_override = env::var("GROK_TOOLS_BUNDLE_RG_PATH").ok();
    let is_release = env::var("PROFILE").as_deref() == Ok("release");
    if path_override.is_none() && !is_release {
        return Ok(());
    }

    // Skip auto-bundling on Windows: ripgrep ships .zip on Windows (not .tar.gz) and we have no zip-extraction path. Returning here BEFORE
    // emitting `cargo:rustc-cfg=bundle_rg` keeps include_bytes! macros gated on cfg(bundle_rg) compiled-out, so the runtime falls back to `rg` on
    // PATH. Users install ripgrep separately (winget / scoop). An explicit GROK_TOOLS_BUNDLE_RG_PATH still bundles regardless of target.
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" && path_override.is_none() {
        return Ok(());
    }

    // Expose cfg so the crate can include the bundled bytes.
    println!("cargo:rustc-cfg=bundle_rg");
    println!("cargo:rustc-env=GROK_TOOLS_RG_VER={}", RG_VER);

    // If a local rg binary is provided, copy it directly (skips target check).
    if let Some(path) = path_override {
        let dest = gen_dir.join(format!("rg-{}-override.bin", RG_VER));
        println!("cargo:rustc-env=GROK_TOOLS_RG_TARGET=override");
        let _ = fs::remove_file(&dest);
        fs::copy(PathBuf::from(path.clone()), &dest).map_err(|e| {
            format!(
                "Failed copying GROK_TOOLS_BUNDLE_RG_PATH: {e} from path {path} to dest {}",
                dest.display()
            )
        })?;
        compress_and_pin(&dest, "RG")?;
        return Ok(());
    }

    // Determine supported ripgrep asset triple for auto-download.
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let asset_triple = match (target_os.as_str(), target_arch.as_str()) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => {
            return Err(format!(
                "Unsupported target for ripgrep bundling: {os}-{arch}. Set GROK_TOOLS_BUNDLE_RG_PATH to a local rg binary for offline or unsupported builds.",
                os = target_os,
                arch = target_arch
            ).into());
        }
    };

    println!("cargo:rustc-env=GROK_TOOLS_RG_TARGET={}", asset_triple);
    let dest = gen_dir.join(format!("rg-{}-{}.bin", RG_VER, asset_triple));
    let _ = fs::remove_file(&dest);

    let url = format!(
        "https://github.com/BurntSushi/ripgrep/releases/download/{v}/ripgrep-{v}-{t}.tar.gz",
        v = RG_VER,
        t = asset_triple
    );

    let bytes: Vec<u8> = fetch_release(&url, "ripgrep", "GROK_TOOLS_BUNDLE_RG_PATH")?;
    check_pinned_sha256(
        RG_TARBALL_SHA256,
        "ripgrep",
        RG_VER,
        asset_triple,
        &url,
        &bytes,
    )?;

    let data = extract_binary_from_tar_gz(&bytes, "rg", "ripgrep")?;
    fs::write(&dest, &data)?;

    compress_and_pin(&dest, "RG")?;
    Ok(())
}
