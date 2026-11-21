//! Pinned, verified download of the Goose CLI.
//!
//! The release asset for this platform is fetched from Goose's GitHub release,
//! checked against the SHA-256 digest GitHub publishes for it (pinned below),
//! and unpacked under `<plugin dir>/goose/<version>/`. Nothing is vendored.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// The Goose release this plugin runs.
pub const GOOSE_VERSION: &str = "1.57.0";

/// One release asset of `GOOSE_VERSION`.
#[derive(Debug, PartialEq, Eq)]
pub struct Asset {
    pub os: &'static str,
    pub arch: &'static str,
    pub name: &'static str,
    pub sha256: &'static str,
}

pub const ASSETS: &[Asset] = &[
    Asset {
        os: "linux",
        arch: "x86_64",
        name: "goose-x86_64-unknown-linux-gnu.tar.gz",
        sha256: "10eb96cb6a159b6e1d38eeedbef6ab64cd28168aad91948f1fa5c34eefdf98e3",
    },
    Asset {
        os: "linux",
        arch: "aarch64",
        name: "goose-aarch64-unknown-linux-gnu.tar.gz",
        sha256: "c32605acfd560aeb2adbf17ec359cc0217e28022a7e647b35a6af5dcfca91749",
    },
    Asset {
        os: "macos",
        arch: "x86_64",
        name: "goose-x86_64-apple-darwin.tar.gz",
        sha256: "5ad5594246841c759b34966e09ca421c09151b589183a8f1720e15e8395834ae",
    },
    Asset {
        os: "macos",
        arch: "aarch64",
        name: "goose-aarch64-apple-darwin.tar.gz",
        sha256: "80d43c49b77302777e9d2fe32faf3c40c1028dafbea1e0a39b0378404a8a074b",
    },
    Asset {
        os: "windows",
        arch: "x86_64",
        name: "goose-x86_64-pc-windows-msvc.zip",
        sha256: "1ab2117ceec37f95be4d3ad0cdb921d3e97fd8b0fa244046631ecf4b7619d502",
    },
];

/// The asset for `os`/`arch` (`std::env::consts` values).
pub fn asset_for(os: &str, arch: &str) -> Option<&'static Asset> {
    ASSETS
        .iter()
        .find(|asset| asset.os == os && asset.arch == arch)
}

/// Fails unless `bytes` hash to `sha256` (lowercase hex).
pub fn verify(bytes: &[u8], sha256: &str) -> Result<(), String> {
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest == sha256 {
        Ok(())
    } else {
        Err(format!(
            "Goose download digest mismatch: expected {sha256}, got {digest}"
        ))
    }
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "goose.exe"
    } else {
        "goose"
    }
}

/// The installed binary under `root`, if this version is already unpacked.
pub fn installed(root: &Path) -> Option<PathBuf> {
    let path = root.join(GOOSE_VERSION).join(binary_name());
    path.is_file().then_some(path)
}

/// Unpacks a verified archive into `dir`, returning the Goose binary path.
pub fn unpack(name: &str, bytes: &[u8], dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    if name.ends_with(".zip") {
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
        archive.extract(dir).map_err(|e| e.to_string())?;
    } else {
        let decoder = flate2::read::GzDecoder::new(bytes);
        tar::Archive::new(decoder)
            .unpack(dir)
            .map_err(|e| e.to_string())?;
    }
    let found = find_binary(dir).ok_or("the Goose archive has no goose binary")?;
    let target = dir.join(binary_name());
    if found != target {
        fs::rename(&found, &target).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    Ok(target)
}

fn find_binary(dir: &Path) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_binary(&path) {
                return Some(found);
            }
        } else if path.file_name().and_then(|n| n.to_str()) == Some(binary_name()) {
            return Some(path);
        }
    }
    None
}

/// Downloads, verifies and unpacks the pinned Goose under `root`, reporting
/// download progress (0-100). Reuses an existing unpacked copy.
pub fn install(root: &Path, progress: &dyn Fn(u8)) -> Result<PathBuf, String> {
    if let Some(path) = installed(root) {
        return Ok(path);
    }
    let asset = asset_for(std::env::consts::OS, std::env::consts::ARCH)
        .ok_or("Goose has no release for this platform")?;
    let url = format!(
        "https://github.com/aaif-goose/goose/releases/download/v{GOOSE_VERSION}/{}",
        asset.name
    );
    let response = ureq::get(&url)
        .call()
        .map_err(|e| format!("Goose download failed: {e}"))?;
    let total: Option<usize> = response
        .header("content-length")
        .and_then(|v| v.parse().ok());
    let mut reader = response.into_reader();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut chunk).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(total) = total.filter(|t| *t > 0) {
            progress(((bytes.len() * 100) / total).min(99) as u8);
        }
    }
    verify(&bytes, asset.sha256)?;
    let staging = root.join(format!(".{GOOSE_VERSION}.partial"));
    let _ = fs::remove_dir_all(&staging);
    unpack(asset.name, &bytes, &staging)?;
    let dir = root.join(GOOSE_VERSION);
    let _ = fs::remove_dir_all(&dir);
    fs::rename(&staging, &dir).map_err(|e| e.to_string())?;
    progress(100);
    installed(root).ok_or_else(|| "the Goose binary disappeared after install".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_picks_the_asset_for_each_target() {
        for (os, arch) in [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("macos", "x86_64"),
            ("macos", "aarch64"),
            ("windows", "x86_64"),
        ] {
            let asset = asset_for(os, arch).expect("asset");
            assert_eq!(asset.sha256.len(), 64);
            assert!(asset.name.starts_with("goose-"));
        }
        assert!(asset_for("windows", "aarch64").is_none());
        assert!(asset_for("freebsd", "x86_64").is_none());
    }

    #[test]
    fn installer_rejects_a_digest_mismatch() {
        let sha_of_abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify(b"abc", sha_of_abc).is_ok());
        let error = verify(b"abd", sha_of_abc).unwrap_err();
        assert!(error.contains("mismatch"));
    }

    #[test]
    fn unpack_finds_the_binary_in_a_tarball() {
        let mut builder = tar::Builder::new(Vec::new());
        let body = b"#!/bin/sh\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, format!("nested/{}", binary_name()), &body[..])
            .unwrap();
        let tarball = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &tarball).unwrap();
        let bytes = gz.finish().unwrap();
        let dir = std::env::temp_dir().join(format!("goose-unpack-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = unpack("x.tar.gz", &bytes, &dir).unwrap();
        assert_eq!(path, dir.join(binary_name()));
        assert!(path.is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
