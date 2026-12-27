//! Native Rust equivalent of LocalLinuxRuntime.baseCommand/prootEnvironment.
//! This prepares PRoot for on-device execution. PRoot is NOT a sandbox;
//! processes retain the application's Android UID and filesystem privileges.
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[derive(Debug, Clone)]
pub struct PRootConfig {
    pub rootfs: PathBuf,
    /// Android's applicationInfo.nativeLibraryDir/libapkproot.so
    pub proot_executable: PathBuf,
    pub loader_library: PathBuf,
    pub native_library_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub app_files_dir: PathBuf,
}

impl PRootConfig {
    /// Check kernel architecture before downloading an ARM root filesystem.
    pub fn supported_host() -> io::Result<()> {
        #[cfg(target_os = "android")]
        {
            // The emulator may translate the UI library, but PRoot needs a
            // native ARM64 kernel ABI to trace the guest's system calls.
            use std::io::Read;
            let mut header = [0u8; 20];
            if let Ok(mut f) = fs::File::open("/system/bin/sh")
                && f.read_exact(&mut header).is_ok()
                && header.starts_with(b"\x7fELF")
                && matches!(u16::from_le_bytes([header[18], header[19]]), 3 | 62)
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Для Debian нужен процессор ARM64. Здесь доступны встроенные инструменты и терминал Android.",
                ));
            }
        }
        Ok(())
    }

    /// Construct an argv/env equivalent to Java LocalLinuxRuntime v1.8.x.
    /// Caller must choose trusted guest args and authorize code execution.
    /// Android may prohibit exec() depending on targetSdk and W^X policy.
    pub fn prepare<I, S>(&self, guest_args: I, workspace: Option<&Path>) -> io::Result<Command>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        if !self.rootfs.join(".apkforge-ready").is_file() {
            return Err(invalid("Debian rootfs is not installed"));
        }
        Self::supported_host()?;
        for file in [&self.proot_executable, &self.loader_library] {
            let meta = fs::symlink_metadata(file)?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(invalid("PRoot executable/loader must be real files"));
            }
        }
        if !self.native_library_dir.is_dir()
            || !self.cache_dir.is_dir()
            || !self.runtime_dir.is_dir()
            || !self.app_files_dir.is_dir()
        {
            return Err(invalid("PRoot native/data directories are missing"));
        }
        let mut argv: Vec<OsString> = guest_args
            .into_iter()
            .map(|arg| arg.as_ref().to_os_string())
            .collect();
        if argv.is_empty()
            || argv.len() > 30
            || argv.iter().any(|arg| {
                let text = arg.to_string_lossy();
                text.len() > 400 || text.contains('\0')
            })
        {
            return Err(invalid("guest command must have 1–30 bounded arguments"));
        }
        let mut command = Command::new(&self.proot_executable);
        command
            .arg("-0")
            .arg("-r")
            .arg(&self.rootfs)
            .arg("-b")
            .arg("/dev")
            .arg("-b")
            .arg("/proc")
            .arg("-b")
            .arg("/sys")
            .arg("-b")
            .arg("/system")
            .arg("-b")
            .arg(format!(
                "{}:/apkforge-native",
                self.native_library_dir.display()
            ))
            .arg("-b")
            .arg(format!("{}:/apkforge-runtime", self.runtime_dir.display()));
        if let Some(workspace) = workspace {
            let real = workspace.canonicalize()?;
            if !real.is_dir() {
                return Err(invalid("workspace must be a directory"));
            }
            // Do not leak arbitrary host paths to guest scripts.
            if !real.starts_with(&self.app_files_dir.canonicalize()?) {
                return Err(invalid("guest workspace is outside app-private storage"));
            }
            command
                .arg("-b")
                .arg(format!("{}:/workspace", real.display()))
                .arg("-w")
                .arg("/workspace")
                .current_dir(real);
        } else {
            command
                .arg("-w")
                .arg("/root")
                .current_dir(&self.app_files_dir);
        }
        command.args(argv.drain(..));
        command
            .env_clear()
            .env("LD_LIBRARY_PATH", &self.native_library_dir)
            .env("PROOT_LOADER", &self.loader_library)
            .env("PROOT_NO_SECCOMP", "1")
            .env("PROOT_TMP_DIR", &self.cache_dir)
            .env("HOME", &self.app_files_dir)
            .env("PATH", "/system/bin:/system/xbin")
            .env("TERM", "xterm-256color")
            .env("ANDROID_ROOT", "/system")
            .env("TMPDIR", &self.cache_dir);
        Ok(command)
    }

    /// Probe an actual guest command, including a deadline for process creation.
    pub fn probe_guest_execution(&self) -> io::Result<()> {
        use std::time::Duration;
        let command = self.prepare(["/usr/bin/true"], None)?;
        let control = self.prepare(["--version"], None)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result =
                crate::toolchain::bounded_run(command, Duration::from_secs(8)).map_err(|guest| {
                    let diagnostic =
                        match crate::toolchain::bounded_run(control, Duration::from_secs(2)) {
                            Ok(_) => "PRoot из APK запустился".to_string(),
                            Err(e) => format!("Не запустился PRoot из APK: {e}"),
                        };
                    io::Error::new(
                        guest.kind(),
                        format!("{diagnostic}. Ошибка запуска Debian: {guest}"),
                    )
                });
            let _ = tx.send(result);
        });
        rx.recv_timeout(Duration::from_secs(12))
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "PRoot не ответил за 12 секунд. Доступен терминал Android.",
                )
            })?
            .map(|_| ())
    }

    /// Executes a strictly caller-approved command, without going through a
    /// Java host. The caller must display an explicit confirmation UI before
    /// passing approved=true. This does not sandbox the user code!
    ///
    /// For interactive PTY sessions and timeouts, use a separate lifecycle-
    /// managed executor; do not call this blocking method on the UI thread.
    pub fn run_approved<I, S>(
        &self,
        guest_args: I,
        workspace: Option<&Path>,
        approved: bool,
    ) -> io::Result<Output>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        if !approved {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "execution not approved by user",
            ));
        }
        let mut command = self.prepare(guest_args, workspace)?;
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.output()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn config() -> PRootConfig {
        let p = std::env::temp_dir().join(format!(
            "apkforge-proot-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = p.join("arm64-linux/rootfs");
        let native = p.join("nativelibs");
        let cache = p.join("cache");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&native).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::write(root.join(".apkforge-ready"), b"ready").unwrap();
        fs::write(native.join("libapkproot.so"), b"fake").unwrap();
        fs::write(native.join("libapkprootloader.so"), b"fake").unwrap();
        PRootConfig {
            rootfs: root,
            proot_executable: native.join("libapkproot.so"),
            loader_library: native.join("libapkprootloader.so"),
            native_library_dir: native,
            runtime_dir: p.join("arm64-linux"),
            cache_dir: cache,
            app_files_dir: p,
        }
    }
    #[test]
    fn working_launcher_does_not_hide_guest_execution_failure() {
        use std::os::unix::fs::PermissionsExt;
        let cfg = config();
        let fake = &cfg.proot_executable;
        fs::write(
            fake,
            br#"#!/bin/sh
for arg; do last="$arg"; done
case "$last" in
  --version) exit 0 ;;
  /usr/bin/true) echo "guest exec denied" >&2; exit 13 ;;
  *) exit 99 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(fake, fs::Permissions::from_mode(0o700)).unwrap();
        let diagnostic = cfg.probe_guest_execution().unwrap_err().to_string();
        assert!(diagnostic.contains("PRoot из APK запустился"));
        assert!(diagnostic.contains("guest exec denied"));
        fs::write(fake, b"#!/bin/sh\nexit 0\n").unwrap();
        assert!(cfg.probe_guest_execution().is_ok());
        fs::remove_dir_all(cfg.app_files_dir).unwrap();
    }

    #[test]
    fn arguments_environment_and_confirmation_match_legacy_behavior() {
        let cfg = config();
        let app = cfg.app_files_dir.clone();
        let ws = app.join("apkforge/projects/test");
        fs::create_dir_all(&ws).unwrap();
        let cmd = cfg
            .prepare(
                [
                    "/usr/bin/env",
                    "-i",
                    "PATH=/usr/bin:/bin",
                    "/bin/bash",
                    "-i",
                ],
                Some(&ws),
            )
            .unwrap();
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &args[..8],
            [
                "-0",
                "-r",
                cfg.rootfs.to_str().unwrap(),
                "-b",
                "/dev",
                "-b",
                "/proc",
                "-b"
            ]
        );
        assert!(args.contains(&"-w".to_string()));
        assert!(args.contains(&"/workspace".to_string()));
        assert!(args.contains(&"/bin/bash".to_string()));
        let env: Vec<_> = cmd.get_envs().collect();
        assert!(
            env.iter()
                .any(|(k, v)| *k == "PROOT_NO_SECCOMP" && v.map(|v| v == "1").unwrap_or(false))
        );
        assert!(
            env.iter()
                .any(|(k, v)| *k == "LD_LIBRARY_PATH" && v.is_some())
        );
        let rejected = cfg.run_approved(["id", "-u"], None, false).unwrap_err();
        assert_eq!(rejected.kind(), io::ErrorKind::PermissionDenied);
        let outside = std::env::temp_dir().join("apkforge-external");
        fs::create_dir_all(&outside).unwrap();
        assert!(cfg.prepare(["id", "-u"], Some(&outside)).is_err());
        assert!(cfg.prepare(["id", "-u", "too\0long"], None).is_err());
        fs::remove_dir_all(app).unwrap();
        let _ = fs::remove_dir(outside);
    }
}
