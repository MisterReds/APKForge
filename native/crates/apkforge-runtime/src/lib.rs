//! Native Rust Debian ARM64 rootfs extraction from a pinned tar.gz archive.
//!
//! No Java, Kotlin, WebView or shell subprocesses are used to unpack files.
//! The compressed rootfs is kept *outside the APK* and fetched/imported
//! on demand. This is not a secure container: PRoot has Android-app UID.
pub mod account;
mod builtin;
mod qwen;
#[cfg(unix)]
mod shell;
mod terminal;
pub use builtin::Builtin;
pub use terminal::{TERMINAL_COLS, TerminalColor, TerminalEvent, TerminalScreen, TerminalSession};
mod toolchain;
pub use toolchain::{ToolchainTask, available_mib};
mod kits;
pub use kits::InstallPlan;
mod proot;
pub use proot::PRootConfig;

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
};

pub const DEBIAN_ARM64_SHA256: &str =
    "ea47ac738292fa96cfad2a7a8cafc254a213747a92acacb23a12266edc9fd620";
const MAX_FILES: usize = 100_000;
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SINGLE: u64 = 350 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub files: usize,
    pub expanded: u64,
    pub hardlinks_copied: usize,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
fn safe_rel(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(segment) => {
                if segment.to_string_lossy().contains('\\') {
                    return Err(invalid("unsafe TAR filename"));
                }
                out.push(segment);
            }
            Component::CurDir => {}
            _ => return Err(invalid("TAR path escapes guest root")),
        }
    }
    Ok(out)
}
pub(crate) fn hash_file(file: &Path) -> io::Result<String> {
    let mut f = File::open(file)?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let len = f.read(&mut buf)?;
        if len == 0 {
            break;
        }
        hash.update(&buf[..len]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
fn require_real_parent(root: &Path, path: &Path) -> io::Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| invalid("path outside archive root"))?;
    let parent = relative.parent().ok_or_else(|| invalid("missing parent"))?;
    let mut current = root.to_path_buf();
    for c in parent.components() {
        current.push(c);
        match fs::symlink_metadata(&current) {
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err(invalid("parent is not a real directory"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&current)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn create_hardlink_or_copy(
    source: &Path,
    destination: &Path,
    force_copy: bool,
) -> io::Result<bool> {
    let meta = fs::symlink_metadata(source)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(invalid("TAR hard link source must be regular file"));
    }
    if meta.len() > MAX_SINGLE {
        return Err(invalid("TAR hard link source too large"));
    }
    if fs::symlink_metadata(destination).is_ok() {
        return Err(invalid("TAR hard link destination exists"));
    }
    if !force_copy {
        if fs::hard_link(source, destination).is_ok() {
            return Ok(false);
        }
    }
    fs::copy(source, destination)?;
    fs::set_permissions(destination, meta.permissions())?;
    Ok(true)
}

/// Extract after verifying SHA256 against an external, explicit pinned value.
///
/// The returned staging directory is already published at <base>/rootfs and
/// contains `.apkforge-ready`. Never delete a previously working rootfs.
/// Symlinks/hardlinks are intentionally created after all ordinary files,
/// preventing archive-controlled symlinks from redirecting file writes.
pub fn install_pinned_rootfs(
    archive_path: impl AsRef<Path>,
    base: impl AsRef<Path>,
    expected_sha256: &str,
) -> io::Result<InstallReport> {
    install_with_options(archive_path.as_ref(), base.as_ref(), expected_sha256, false)
}

fn install_with_options(
    archive_path: &Path,
    base: &Path,
    expected_sha256: &str,
    force_copy_hardlinks: bool,
) -> io::Result<InstallReport> {
    if expected_sha256.len() != 64 || !expected_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("invalid SHA256 pin"));
    }
    if !hash_file(archive_path)?.eq_ignore_ascii_case(expected_sha256) {
        return Err(invalid(
            "Debian rootfs checksum does not match pinned SHA256",
        ));
    }
    fs::create_dir_all(base)?;
    let active = base.join("rootfs");
    if fs::symlink_metadata(&active).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "existing rootfs must never be overwritten",
        ));
    }
    let stage = base.join("rootfs-pending");
    if stage.exists() {
        // Only the installer-owned staging directory can be discarded.
        if fs::symlink_metadata(&stage)?.file_type().is_symlink() {
            return Err(invalid("staging directory is a symlink"));
        }
        fs::remove_dir_all(&stage)?;
    }
    fs::create_dir(&stage)?;
    let result = (|| -> io::Result<InstallReport> {
        let input = GzDecoder::new(BufReader::new(File::open(archive_path)?));
        let mut tar = tar::Archive::new(input);
        let mut hardlinks = Vec::new();
        let mut symlinks = Vec::new();
        let mut dirs = Vec::new();
        let mut report = InstallReport::default();
        for row in tar.entries()? {
            let mut row = row?;
            let relative = safe_rel(&row.path()?)?;
            if relative.as_os_str().is_empty() {
                continue;
            }
            let output = stage.join(&relative);
            let typ = row.header().entry_type();
            report.files += 1;
            if report.files > MAX_FILES {
                return Err(invalid("too many files in Debian rootfs"));
            }
            match typ {
                tar::EntryType::Regular | tar::EntryType::Continuous => {
                    let size = row.size();
                    if size > MAX_SINGLE {
                        return Err(invalid("TAR file too large"));
                    }
                    report.expanded = report
                        .expanded
                        .checked_add(size)
                        .ok_or_else(|| invalid("expanded size overflow"))?;
                    if report.expanded > MAX_UNPACKED {
                        return Err(invalid("rootfs exceeds 2 GiB limit"));
                    }
                    require_real_parent(&stage, &output)?;
                    let mut f = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&output)?;
                    if io::copy(&mut row, &mut f)? != size {
                        return Err(invalid("TAR truncated"));
                    }
                    f.flush()?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = row.header().mode()?.min(0o777) & 0o755;
                        fs::set_permissions(&output, fs::Permissions::from_mode(mode | 0o400))?;
                    }
                }
                tar::EntryType::Directory => {
                    require_real_parent(&stage, &output)?;
                    if output.exists() && !output.is_dir() {
                        return Err(invalid("directory replaces a file"));
                    }
                    fs::create_dir_all(&output)?;
                    dirs.push(output);
                }
                tar::EntryType::Link => {
                    let target = row
                        .link_name()?
                        .ok_or_else(|| invalid("hardlink without target"))?;
                    hardlinks.push((output, safe_rel(&target)?));
                }
                tar::EntryType::Symlink => {
                    let target = row
                        .link_name()?
                        .ok_or_else(|| invalid("symlink without target"))?;
                    if target.as_os_str().is_empty() {
                        return Err(invalid("empty symlink"));
                    }
                    symlinks.push((output, target.into_owned()));
                }
                _ => { /* Never create block devices, fifos or special TAR nodes */ }
            }
        }
        // Link targets refer to archive-root paths (GNU tar hardlink format).
        for (output, relative) in hardlinks {
            let source = stage.join(relative);
            require_real_parent(&stage, &output)?;
            if create_hardlink_or_copy(&source, &output, force_copy_hardlinks)? {
                report.hardlinks_copied += 1;
            }
        }
        #[cfg(unix)]
        for (output, target) in symlinks {
            use std::os::unix::fs::symlink;
            require_real_parent(&stage, &output)?;
            if fs::symlink_metadata(&output).is_err() {
                symlink(&target, &output)?;
            } else {
                return Err(invalid("symlink overwrites existing file"));
            }
        }
        #[cfg(not(unix))]
        if !symlinks.is_empty() {
            return Err(invalid("symlinks require Unix filesystem"));
        }
        // Verify essential executable paths before publishing.
        for path in ["usr/bin/env", "usr/bin/apt-get", "usr/bin/perl"] {
            if !stage.join(path).is_file() {
                return Err(invalid("Debian image missing essential executable"));
            }
        }
        let _ = dirs;
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(stage.join(".apkforge-ready"))?;
        f.write_all(b"apkforge-rust-rootfs-v1\n")?;
        f.sync_all()?;
        fs::rename(&stage, &active)?;
        Ok(report)
    })();
    if result.is_err() {
        // No rooted symlink-following recursion.
        let _ = fs::remove_dir_all(stage);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn hardlink_fallback_preserves_exec_and_refuses_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "apkforge-hardlink-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("perl");
        let target = dir.join("perl5.36.0");
        fs::write(&source, b"fake executable binary").unwrap();
        assert!(create_hardlink_or_copy(&source, &target, true).unwrap());
        assert_eq!(fs::read(&target).unwrap(), fs::read(&source).unwrap());
        assert!(create_hardlink_or_copy(&source, &target, true).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("/etc/passwd", dir.join("bad")).unwrap();
            assert!(
                create_hardlink_or_copy(&dir.join("bad"), &dir.join("bad-dest"), true).is_err()
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_bad_archive_path_and_checksum_without_writing_rootfs() {
        assert!(safe_rel(Path::new("../etc/passwd")).is_err());
        assert!(safe_rel(Path::new("/etc/passwd")).is_err());
        let base = std::env::temp_dir().join(format!("apkforge-bad-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let archive = base.join("archive.tgz");
        {
            let encoder = GzEncoder::new(File::create(&archive).unwrap(), Compression::fast());
            let mut writer = tar::Builder::new(encoder);
            let bytes = b"hello";
            let mut header = tar::Header::new_gnu();
            header.set_path("index.html").unwrap();
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            writer.append(&header, &bytes[..]).unwrap();
            writer.finish().unwrap();
        }
        assert!(install_pinned_rootfs(&archive, base.join("install"), &"0".repeat(64)).is_err());
        assert!(!base.join("install/rootfs").exists());
        fs::remove_dir_all(base).unwrap();
    }
}
