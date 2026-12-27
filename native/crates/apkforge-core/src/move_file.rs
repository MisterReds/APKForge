//! Install completed files without replacing an existing destination.
//! Android application domains can rename their files but cannot create
//! hard links. In particular, link(2) must never be required for signing.
use std::{fs, io, path::Path};

/// Within APKForge's private filesystem. Only accepts regular source files.
/// Keep the source intact on failure and reject occupied names, including
/// dangling symlinks. The two paths must be on the same filesystem.
pub fn move_new(src: &Path, dest: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(src)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Ожидался обычный файл.",
        ));
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        use libc::{c_char, c_int, c_uint};
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        type Rename =
            unsafe extern "C" fn(c_int, *const c_char, c_int, *const c_char, c_uint) -> c_int;
        // Android's NDK exports renameat2 from API 30. Older devices must
        // still be able to load the app, so do not import the symbol at link time.
        let lib = libloading::os::unix::Library::this();
        // SAFETY: Bionic and glibc have this signature, and the C strings are
        // valid for the duration of the call. RENAME_NOREPLACE is 1 on both.
        if let Ok(rename) = unsafe { lib.get::<Rename>(b"renameat2\0") } {
            let from = CString::new(src.as_os_str().as_bytes())?;
            let to = CString::new(dest.as_os_str().as_bytes())?;
            if unsafe {
                rename(
                    libc::AT_FDCWD,
                    from.as_ptr(),
                    libc::AT_FDCWD,
                    to.as_ptr(),
                    1,
                )
            } == 0
            {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if !matches!(
                err.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) {
                return Err(err);
            }
        }
    }
    reserve_and_rename(src, dest)
}

// Fallback for older Android: reserve an unused name with O_EXCL before
// replacing only that empty reservation. No partial bytes become visible.
// Signing rejects an incomplete pair on a later start after a power loss.
fn reserve_and_rename(src: &Path, dest: &Path) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let _reserved = opts.open(dest)?;
    if let Err(err) = fs::rename(src, dest) {
        let _ = fs::remove_file(dest);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn platform_and_fallback_never_clobber_files_or_links() {
        for install in [move_new, reserve_and_rename] {
            let store = crate::tests::store();
            let root = store.workspace_root();
            let from = root.join("new");
            let to = root.join("existing");
            fs::write(&from, "pending").unwrap();
            fs::write(&to, "original").unwrap();
            assert_eq!(
                install(&from, &to).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert_eq!(fs::read(&to).unwrap(), b"original");
            fs::remove_file(&to).unwrap();
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink("missing", &to).unwrap();
                assert!(install(&from, &to).is_err());
                assert!(to.is_symlink());
                fs::remove_file(&to).unwrap();
            }
            install(&from, &to).unwrap();
            assert_eq!(fs::read(&to).unwrap(), b"pending");
            assert!(!from.exists());
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn failed_rename_cleans_up_its_reservation() {
        let store = crate::tests::store();
        let root = store.workspace_root();
        let to = root.join("reserved");
        assert!(reserve_and_rename(&root.join("missing"), &to).is_err());
        assert!(!to.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
