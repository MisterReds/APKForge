//! On-demand Debian ARM64 compilers, Android SDK/NDK and Gradle.
//!
//! Small APKForge Rust host ships NO JDK, SDK, NDK, Node.js, or Debian
//! binary blobs. The user's authorized PRoot Debian downloads them itself
//! using HTTPS only; SHA256 of downloaded binary releases is checked by Rust
//! before extraction. No Java/Kotlin application source in APKForge.
use super::{hash_file, proot::PRootConfig};
use std::{
    ffi::OsString,
    fs::{self},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub const DEBIAN_SHA: &str = "e8aec582d9747d2837a39db4c7b4a443b1e28562159b1ad600f6237f25b83900";
const DEBIAN_URL: &str = "https://raw.githubusercontent.com/debuerreotype/docker-debian-artifacts/c6456e3451089a15330de6fa33c75d47fa1ef247/bookworm/slim/oci/blobs/rootfs.tar.gz";
fn download_debian(path: &Path, status: &mut impl FnMut(String)) -> io::Result<()> {
    use std::io::Write;
    const SIZE: usize = 28_154_115;
    let client: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(600)))
        .max_redirects(0)
        .build()
        .into();
    let mut response = client
        .get(DEBIAN_URL)
        .call()
        .map_err(|e| io::Error::other(format!("Не удалось скачать Debian с GitHub: {e}")))?;
    if response.status().as_u16() != 200 {
        return Err(invalid("Ответ GitHub не содержит архив"));
    }
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let mut input = response.body_mut().as_reader();
    let mut buffer = [0u8; 64 * 1024];
    let mut done = 0;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let prev = done * 100 / SIZE;
        done += n;
        if done > SIZE {
            return Err(invalid("Слишком большой архив Debian"));
        }
        out.write_all(&buffer[..n])?;
        if done * 100 / SIZE > prev {
            status(format!("Загружаю Debian · {}%", done * 100 / SIZE))
        }
    }
    if done != SIZE {
        return Err(invalid("Загрузка прервана. Повтори установку."));
    }
    out.sync_all()
}
#[test]
#[ignore = "downloads the pinned ARM64 image"]
fn test_live_debian() {
    let dir = std::env::temp_dir().join(format!("forge-debian-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let archive = dir.join("base.gz");
    download_debian(&archive, &mut |_| {}).unwrap();
    let report = super::install_pinned_rootfs(&archive, &dir, DEBIAN_SHA).unwrap();
    assert!(report.files > 3000 && dir.join("rootfs/bin/bash").exists());
    assert!(super::install_pinned_rootfs(&archive, &dir, DEBIAN_SHA).is_err());
    fs::remove_dir_all(dir).unwrap();
}

const SDK_URL: &str = "https://github.com/lzhiyong/termux-ndk/releases/download/android-sdk/android-sdk-aarch64.tar.xz";
const SDK_SHA: &str = "8a23d2a10897ad74e34e10d7d2647ed450fad194d622b8b46e1ebd44557171ad";
const NDK_URL: &str = "https://github.com/lzhiyong/termux-ndk/releases/download/android-ndk/android-ndk-r29-aarch64.tar.xz";
const NDK_SHA: &str = "02e10e4ddfe8deaeb0bd0cf29d04c981ed5bc8a5d6b560ebb9e7661f472d684b";
const GRADLE_URL: &str = "https://services.gradle.org/distributions/gradle-8.14.3-bin.zip";
const GRADLE_SHA: &str = "bd71102213493060956ec229d946beee57158dbd89d0e62b91bca0fa2c5f3531";
// Rustup 1.29.0 for GNU/Linux ARM64; K11 checked this exact SHA256
// against the official static.rust-lang.org .sha256 on Nov 25 2026.
const RUSTUP_URL: &str =
    "https://static.rust-lang.org/rustup/archive/1.29.0/aarch64-unknown-linux-gnu/rustup-init";
const RUSTUP_SHA: &str = "9732d6c5e2a098d3521fca8145d826ae0aaa067ef2385ead08e6feac88fa5792";
const RUSTUP_SIZE_MAX: &str = "26214400";
// Node.js v22.23.5 official ARM64 GNU/Linux package; SHA256 from
// nodejs.org/dist/v22.23.5/SHASUMS256.txt, 2026-11-25.
const NODE22_URL: &str = "https://nodejs.org/dist/v22.23.5/node-v22.23.5-linux-arm64.tar.xz";
const NODE22_SHA: &str = "2babb9eb5264860d540849f4b064a6fbdebcdc323657d9d382ce23d313fd5e09";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolchainTask {
    Debian,
    Utilities,
    DebianCompilers,
    AndroidSdk,
    AndroidNdk,
    ModernGradle,
    RustAndroidTarget,
    Node22,
    CodexCli,
    QwenCli,
}
impl ToolchainTask {
    pub fn description(self) -> &'static str {
        match self {
            Self::Debian => "Debian ARM64",
            Self::Utilities => "Утилиты Debian",
            Self::DebianCompilers => "Rust/Cargo, Clang, JDK 17, Node.js, Gradle и Python",
            Self::AndroidSdk => "Android SDK для ARM64",
            Self::AndroidNdk => "Android NDK для ARM64",
            Self::ModernGradle => "Gradle 8.14.3",
            Self::RustAndroidTarget => "Официальный Rustup, Android target и cargo-ndk",
            Self::Node22 => "Node.js 22 (для официальных агентных CLI)",
            Self::CodexCli => "OpenAI Codex CLI (официальный npm-пакет)",
            Self::QwenCli => "Qwen Code CLI (официальный npm-пакет)",
        }
    }
    pub fn min_disk_mib(self) -> u64 {
        match self {
            Self::Debian => 200,
            Self::Utilities => 275,
            Self::DebianCompilers => 2048,
            Self::AndroidSdk => 2100,
            Self::AndroidNdk => 3000,
            Self::ModernGradle => 950,
            Self::RustAndroidTarget => 2200,
            Self::Node22 => 950,
            Self::CodexCli => 900,
            Self::QwenCli => 1200,
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn find_native_activity_output(workspace: &Path) -> io::Result<std::path::PathBuf> {
    let out = workspace.join("apkforge-target/aarch64-linux-android/release");
    let mut libraries = fs::read_dir(out)?.filter_map(|entry| {
        let entry = entry.ok()?;
        let file = entry.file_name();
        let name = file.to_str()?;
        let basename = name.strip_prefix("lib")?.strip_suffix(".so")?;
        (!basename.is_empty()
            && basename
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && entry.file_type().ok()?.is_file())
        .then(|| entry.path())
    });
    match (libraries.next(), libraries.next()) {
        (Some(library), None) => Ok(library),
        _ => Err(invalid(
            "Cargo должен собрать одну библиотеку: добавь crate-type = [\"cdylib\"] в [lib] файла Cargo.toml",
        )),
    }
}

pub fn available_mib(path: &Path) -> io::Result<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| invalid("invalid storage path"))?;
    let mut data = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(c.as_ptr(), data.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let data = unsafe { data.assume_init() };
    let available = (data.f_bavail as u64).saturating_mul(data.f_frsize as u64);
    Ok(available / 1024 / 1024)
}
pub(crate) fn require_free(path: &Path, min_mib: u64) -> io::Result<()> {
    let available = available_mib(path)?;
    if available < min_mib {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("Нужно не менее {min_mib} МБ, свободно {available} МБ."),
        ));
    }
    Ok(())
}

fn keep_tail(out: &Arc<Mutex<String>>, bytes: &[u8]) {
    let mut log = out.lock().unwrap_or_else(|p| p.into_inner());
    log.push_str(&String::from_utf8_lossy(bytes));
    if log.len() > 20_000 {
        // Preserve UTF-8 boundaries.
        let mut trim = log.len() - 15_000;
        while !log.is_char_boundary(trim) {
            trim += 1;
        }
        log.drain(..trim);
    }
}

fn spawn_drain(
    mut reader: impl Read + Send + 'static,
    log: Arc<Mutex<String>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => keep_tail(&log, &buf[..n]),
            }
        }
    })
}

/// PRoot is not a sandbox. Only callers who deliberately selected an
/// installer task in the UI should invoke this function.
pub(crate) fn bounded_run(mut command: Command, timeout: Duration) -> io::Result<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    let mut child = command.spawn()?;
    let log = Arc::new(Mutex::new(String::new()));
    let out = spawn_drain(
        child.stdout.take().ok_or_else(|| invalid("no stdout"))?,
        Arc::clone(&log),
    );
    let err = spawn_drain(
        child.stderr.take().ok_or_else(|| invalid("no stderr"))?,
        Arc::clone(&log),
    );
    let started = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > timeout {
            // Kill this job's own group, including descendants holding output pipes.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("command exceeded {} seconds", timeout.as_secs()),
            ));
        }
        thread::sleep(Duration::from_millis(160));
    };
    for _ in 0..20 {
        if out.is_finished() && err.is_finished() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if out.is_finished() {
        let _ = out.join();
    }
    if err.is_finished() {
        let _ = err.join();
    }
    let result = log.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if !code.success() {
        return Err(io::Error::other(format!(
            "command exited with {code}: {}",
            result
                .chars()
                .rev()
                .take(1300)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        )));
    }
    Ok(result)
}

fn as_strings(words: &[&str]) -> Vec<OsString> {
    words.iter().map(|word| OsString::from(word)).collect()
}
impl PRootConfig {
    pub(crate) fn run_guest(&self, args: &[&str], seconds: u64) -> io::Result<String> {
        let cmd = self.prepare(as_strings(args), None)?;
        bounded_run(cmd, Duration::from_secs(seconds))
    }

    fn download_and_unpack(
        &self,
        spec: ArchiveTask,
        status: &mut impl FnMut(String),
    ) -> io::Result<()> {
        let guest_path = spec.guest_path();
        let local = self.runtime_dir.join(spec.filename);
        fs::create_dir_all(&self.runtime_dir)?;
        match fs::symlink_metadata(&local) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(invalid("unsafe existing toolchain archive path"));
            }
            Ok(_) => {
                // Interrupted earlier download: this exact installer-owned
                // filename is safe to discard; do not strand the user.
                fs::remove_file(&local)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let outcome = (|| -> io::Result<()> {
            status(format!("Скачивание {} через HTTPS...", spec.label));
            // In guest: fixed argv, no shell interpolation, redirects only HTTPS.
            self.run_guest(
                &[
                    "/usr/bin/env",
                    "-i",
                    "PATH=/usr/bin:/bin",
                    "HOME=/root",
                    "/usr/bin/curl",
                    "--fail",
                    "--location",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--max-time",
                    "1600",
                    "--max-filesize",
                    spec.max_bytes,
                    "--output",
                    guest_path,
                    spec.url,
                ],
                1700,
            )?;
            if fs::metadata(&local)?.len() > spec.max_bytes.parse::<u64>().unwrap_or(0) {
                return Err(invalid("downloaded archive is too large"));
            }
            status(format!("Проверяю SHA256 {}...", spec.label));
            if !hash_file(&local)?.eq_ignore_ascii_case(spec.sha256) {
                return Err(invalid(
                    "downloaded archive hash differs from trusted original",
                ));
            }
            status(format!("Распаковываю {}...", spec.label));
            self.run_guest(
                &[
                    "/usr/bin/env",
                    "-i",
                    "PATH=/usr/bin:/bin",
                    "HOME=/root",
                    "/usr/bin/mkdir",
                    "-p",
                    spec.guest_dest,
                ],
                45,
            )?;
            let extraction = if spec.extractor == "/usr/bin/tar" {
                vec![
                    "/usr/bin/env",
                    "-i",
                    "PATH=/usr/bin:/bin",
                    "HOME=/root",
                    "/usr/bin/tar",
                    "-xJf",
                    guest_path,
                    "-C",
                    spec.guest_dest,
                    "--strip-components=1",
                ]
            } else {
                vec![
                    "/usr/bin/env",
                    "-i",
                    "PATH=/usr/bin:/bin",
                    "HOME=/root",
                    "/usr/bin/unzip",
                    "-oq",
                    guest_path,
                    "-d",
                    spec.guest_dest,
                ]
            };
            self.run_guest(&extraction, 1200)?;
            let check = self.rootfs.join(spec.postcheck);
            if !check.is_file() {
                return Err(invalid(
                    "toolchain archive extracted but required file is missing",
                ));
            }
            status(format!("{} установлен.", spec.label));
            Ok(())
        })();
        // The exact, checked binary archive never needs to remain on device.
        let _ = fs::remove_file(local);
        outcome
    }

    fn install_rust_android_target(&self, status: &mut impl FnMut(String)) -> io::Result<()> {
        let binary = self.runtime_dir.join("rustup-init-1.29.0");
        let guest = "/apkforge-runtime/rustup-init-1.29.0";
        fs::create_dir_all(&self.runtime_dir)?;
        let outcome = (|| -> io::Result<()> {
            match fs::symlink_metadata(&binary) {
                Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                    return Err(invalid("unsafe Rustup installer file"));
                }
                Ok(_) => fs::remove_file(&binary)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            status("Скачиваю закреплённый Rustup 1.29.0 ARM64...".into());
            self.run_guest(
                &[
                    "/usr/bin/env",
                    "-i",
                    "HOME=/root",
                    "PATH=/usr/bin:/bin",
                    "/usr/bin/curl",
                    "--fail",
                    "--location",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--max-time",
                    "700",
                    "--max-filesize",
                    RUSTUP_SIZE_MAX,
                    "--output",
                    guest,
                    RUSTUP_URL,
                ],
                780,
            )?;
            if fs::metadata(&binary)?.len() > RUSTUP_SIZE_MAX.parse::<u64>().unwrap() {
                return Err(invalid("Rustup archive size exceeds limit"));
            }
            if !hash_file(&binary)?.eq_ignore_ascii_case(RUSTUP_SHA) {
                return Err(invalid("Rustup SHA256 does not match pinned archive"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
            }
            status("Устанавливаю стабильный Rust toolchain через проверенный Rustup...".into());
            self.run_guest(
                &[
                    "/usr/bin/env",
                    "-i",
                    "HOME=/root",
                    "PATH=/usr/local/bin:/usr/bin:/bin",
                    "RUSTUP_INIT_SKIP_PATH_CHECK=yes",
                    guest,
                    "-y",
                    "--profile",
                    "minimal",
                    "--default-toolchain",
                    "stable",
                    "--no-modify-path",
                ],
                1800,
            )?;
            status("Добавляю target aarch64-linux-android...".into());
            self.run_guest(
                &[
                    "/usr/bin/env",
                    "-i",
                    "HOME=/root",
                    "PATH=/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
                    "/root/.cargo/bin/rustup",
                    "target",
                    "add",
                    "aarch64-linux-android",
                ],
                1000,
            )?;
            status("Устанавливаю cargo-ndk через crates.io...".into());
            self.run_guest(
                &[
                    "/usr/bin/env",
                    "-i",
                    "HOME=/root",
                    "PATH=/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
                    "ANDROID_NDK_HOME=/opt/android/ndk",
                    "/root/.cargo/bin/cargo",
                    "install",
                    "--locked",
                    "cargo-ndk",
                ],
                2500,
            )?;
            for (binary, arg) in [
                ("/root/.cargo/bin/rustc", "--version"),
                ("/root/.cargo/bin/cargo", "--version"),
                ("/root/.cargo/bin/cargo-ndk", "--version"),
            ] {
                self.run_guest(
                    &[
                        "/usr/bin/env",
                        "-i",
                        "HOME=/root",
                        "PATH=/root/.cargo/bin:/usr/bin:/bin",
                        binary,
                        arg,
                    ],
                    90,
                )?;
            }
            status("Нативный Rust Android target и cargo-ndk установлены".into());
            Ok(())
        })();
        let _ = fs::remove_file(binary);
        outcome
    }

    pub(crate) fn ndk_linker(&self) -> io::Result<String> {
        let prebuilt = self.rootfs.join("opt/android/ndk/toolchains/llvm/prebuilt");
        let mut linkers = fs::read_dir(prebuilt)
            .map_err(|_| invalid("install the ARM64 Android NDK first"))?
            .collect::<io::Result<Vec<_>>>()?;
        linkers.sort_by_key(|entry| entry.file_name());
        let linker =
            linkers
                .iter()
                .filter_map(|entry| {
                    let os = entry.file_name();
                    let name = os.to_str()?;
                    if !name.starts_with("linux-")
                        || !name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    {
                        return None;
                    }
                    let suffix = "bin/aarch64-linux-android26-clang";
                    entry.path().join(suffix).is_file().then(|| {
                        format!("/opt/android/ndk/toolchains/llvm/prebuilt/{name}/{suffix}")
                    })
                })
                .next()
                .ok_or_else(|| invalid("Android NDK has no ARM64 API 26 Clang driver"))?;
        Ok(linker)
    }
    /// Compile trusted staged source only after direct user consent. Cargo may
    /// execute build scripts and proc macros; PRoot is not a sandbox.
    pub fn compile_native_activity(&self, workspace: &Path) -> io::Result<()> {
        if !workspace.join("Cargo.toml").is_file() {
            return Err(invalid("Не найден Cargo.toml в корне Rust-проекта"));
        }
        let linker = self.ndk_linker()?;
        if !self.rootfs.join("root/.cargo/bin/cargo").is_file() {
            return Err(invalid("Установи Rust Android target на вкладке «Linux»"));
        }
        self.probe_guest_execution()?;
        let linker_env = format!("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER={linker}");
        // Only target objects get the Android linker flags; build.rs and proc
        // macros still need to compile for the Debian host architecture.
        let mut args = vec![
            "/usr/bin/env",
            "-i",
            "HOME=/root",
            "PATH=/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
            "CARGO_HOME=/root/.cargo",
            "CARGO_INCREMENTAL=0",
            "CARGO_PROFILE_RELEASE_OPT_LEVEL=s",
            "CARGO_PROFILE_RELEASE_PANIC=abort",
            "CARGO_PROFILE_RELEASE_STRIP=symbols",
            &linker_env,
            "CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384",
            "/root/.cargo/bin/cargo",
            "build",
            "--lib",
            "--release",
            "--offline",
            "--jobs=2",
            "--target=aarch64-linux-android",
            "--target-dir=/workspace/apkforge-target",
        ];
        if workspace.join("Cargo.lock").is_file() {
            args.push("--locked");
        }
        let cmd = self.prepare(args, Some(workspace))?;
        bounded_run(cmd, Duration::from_secs(300))?;
        let lib = find_native_activity_output(workspace)?;
        fs::rename(lib, workspace.join("libforge_project.so"))
    }

    fn bootstrap(&self, mut status: impl FnMut(String)) -> io::Result<()> {
        Self::supported_host()?;
        if self.rootfs.join(".apkforge-ready").is_file() {
            return self.probe_guest_execution();
        }
        require_free(&self.app_files_dir, 200)?;
        fs::create_dir_all(&self.runtime_dir)?;
        fs::create_dir_all(&self.cache_dir)?;
        let path = self.runtime_dir.join("bookworm.tar.gz.part");
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let result = (|| {
            status("Загружаю Debian ARM64 с GitHub…".into());
            download_debian(&path, &mut status)?;
            status("Проверяю SHA-256 и распаковываю Debian…".into());
            super::install_pinned_rootfs(&path, &self.runtime_dir, DEBIAN_SHA)?;
            status("Debian распакован. Проверяю запуск программ…".into());
            self.probe_guest_execution()
                .map_err(|e| io::Error::other(format!("Файлы установлены. {e}")))
        })();
        let _ = fs::remove_file(&path);
        result
    }

    /// Install the chosen stage on-device. **Must run on an application
    /// worker thread, after explicit user confirmation.** Logs are bounded
    /// to prevent untrusted subprocess output consuming memory.
    pub fn install_toolchain(
        &self,
        task: ToolchainTask,
        mut status: impl FnMut(String),
    ) -> io::Result<()> {
        if task == ToolchainTask::Debian {
            return self.bootstrap(status);
        }
        if !self.rootfs.join(".apkforge-ready").is_file() {
            return Err(invalid("install Debian ARM64 before toolchains"));
        }
        self.probe_guest_execution()?;
        require_free(&self.app_files_dir, task.min_disk_mib())?;
        match task {
            ToolchainTask::Debian => unreachable!(),
            ToolchainTask::DebianCompilers | ToolchainTask::Utilities => {
                status("Обновляю Debian ARM64 репозитории...".into());
                self.run_guest(
                    &[
                        "/usr/bin/env",
                        "-i",
                        "PATH=/usr/bin:/bin",
                        "HOME=/root",
                        "DEBIAN_FRONTEND=noninteractive",
                        "/usr/bin/apt-get",
                        "update",
                        "-o",
                        "Acquire::Retries=2",
                    ],
                    600,
                )?;
                if task == ToolchainTask::Utilities {
                    status("Устанавливаю curl, git, сертификаты и распаковщики…".into());
                    self.run_guest(
                        &[
                            "/usr/bin/env",
                            "-i",
                            "PATH=/usr/bin:/bin",
                            "HOME=/root",
                            "DEBIAN_FRONTEND=noninteractive",
                            "/usr/bin/apt-get",
                            "install",
                            "-y",
                            "--no-install-recommends",
                            "ca-certificates",
                            "git",
                            "curl",
                            "unzip",
                            "zip",
                            "xz-utils",
                        ],
                        1000,
                    )?;
                    return Ok(());
                }
                status("Устанавливаю компиляторы Rust/Cargo, Clang, JDK, Node.js...".into());
                self.run_guest(
                    &[
                        "/usr/bin/env",
                        "-i",
                        "PATH=/usr/bin:/bin",
                        "HOME=/root",
                        "DEBIAN_FRONTEND=noninteractive",
                        "/usr/bin/apt-get",
                        "install",
                        "-y",
                        "--no-install-recommends",
                        "rustc",
                        "cargo",
                        "clang",
                        "lld",
                        "build-essential",
                        "pkg-config",
                        "openjdk-17-jdk-headless",
                        "gradle",
                        "nodejs",
                        "npm",
                        "python3",
                        "python3-pytest",
                        "git",
                        "ca-certificates",
                        "unzip",
                        "zip",
                        "curl",
                        "xz-utils",
                    ],
                    2700,
                )?;
                // Check versions inside PRoot, never follow absolute Debian
                // alternatives symlinks on the Android host filesystem.
                for (binary, argument) in [
                    ("/usr/bin/rustc", "--version"),
                    ("/usr/bin/cargo", "--version"),
                    ("/usr/bin/clang", "--version"),
                    ("/usr/bin/javac", "-version"),
                ] {
                    self.run_guest(
                        &[
                            "/usr/bin/env",
                            "-i",
                            "PATH=/usr/bin:/bin",
                            "HOME=/root",
                            binary,
                            argument,
                        ],
                        90,
                    )?;
                }
                status("Компиляторы ARM64 проверены и готовы".into());
                Ok(())
            }
            ToolchainTask::AndroidSdk => {
                if !self.rootfs.join("usr/bin/curl").is_file() {
                    return Err(invalid("first install compilers including curl"));
                }
                self.download_and_unpack(ArchiveTask::sdk(), &mut status)
            }
            ToolchainTask::AndroidNdk => {
                if !self
                    .rootfs
                    .join("opt/android/sdk/platforms/android-35/android.jar")
                    .is_file()
                {
                    return Err(invalid("install Android SDK before NDK"));
                }
                self.download_and_unpack(ArchiveTask::ndk(), &mut status)
            }
            ToolchainTask::ModernGradle => {
                if !self.rootfs.join("usr/bin/unzip").is_file() {
                    return Err(invalid("install compilers including unzip"));
                }
                self.download_and_unpack(ArchiveTask::gradle(), &mut status)
            }
            ToolchainTask::Node22 => {
                if fs::symlink_metadata(self.rootfs.join("usr/bin/curl")).is_err() {
                    return Err(invalid("install Debian compilers including curl first"));
                }
                self.download_and_unpack(ArchiveTask::node22(), &mut status)
            }
            ToolchainTask::CodexCli | ToolchainTask::QwenCli => {
                if !self.rootfs.join("opt/node-v22/bin/node").is_file() {
                    return Err(invalid("install Node.js 22 before agent CLI"));
                }
                let (package, command, label) = if task == ToolchainTask::CodexCli {
                    ("@openai/codex@latest", "/opt/node-v22/bin/codex", "Codex")
                } else {
                    (
                        "@qwen-code/qwen-code@latest",
                        "/opt/node-v22/bin/qwen",
                        "Qwen",
                    )
                };
                status(format!(
                    "Устанавливаю официальный {label} CLI через npm (может выполнять установочные сценарии пакета)..."
                ));
                self.run_guest(
                    &[
                        "/usr/bin/env",
                        "-i",
                        "HOME=/root",
                        "PATH=/opt/node-v22/bin:/usr/local/bin:/usr/bin:/bin",
                        "NPM_CONFIG_UPDATE_NOTIFIER=false",
                        "/opt/node-v22/bin/npm",
                        "install",
                        "-g",
                        "--no-audit",
                        "--no-fund",
                        package,
                    ],
                    1800,
                )?;
                self.run_guest(
                    &[
                        "/usr/bin/env",
                        "-i",
                        "HOME=/root",
                        "PATH=/opt/node-v22/bin:/usr/bin:/bin",
                        command,
                        "--version",
                    ],
                    90,
                )?;
                status(format!(
                    "{label} CLI установлен. Для подписки выполни вход через интерактивный терминал."
                ));
                Ok(())
            }
            ToolchainTask::RustAndroidTarget => {
                if !self
                    .rootfs
                    .join("opt/android/ndk/source.properties")
                    .is_file()
                {
                    return Err(invalid("install Android NDK before Rust Android target"));
                }
                if fs::symlink_metadata(self.rootfs.join("usr/bin/curl")).is_err() {
                    return Err(invalid("install Debian compilers including curl first"));
                }
                self.install_rust_android_target(&mut status)
            }
        }
    }
}
#[derive(Clone, Copy)]
struct ArchiveTask {
    label: &'static str,
    url: &'static str,
    sha256: &'static str,
    filename: &'static str,
    max_bytes: &'static str,
    guest_dest: &'static str,
    postcheck: &'static str,
    extractor: &'static str,
}
impl ArchiveTask {
    fn guest_path(&self) -> &'static str {
        match self.filename {
            "android-sdk-aarch64.tar.xz" => "/apkforge-runtime/android-sdk-aarch64.tar.xz",
            "android-ndk-r29-aarch64.tar.xz" => "/apkforge-runtime/android-ndk-r29-aarch64.tar.xz",
            "gradle-8.14.3-bin.zip" => "/apkforge-runtime/gradle-8.14.3-bin.zip",
            "node-v22.23.5-linux-arm64.tar.xz" => {
                "/apkforge-runtime/node-v22.23.5-linux-arm64.tar.xz"
            }
            _ => unreachable!("private trusted variants only"),
        }
    }
    fn sdk() -> Self {
        Self {
            label: "Android SDK",
            url: SDK_URL,
            sha256: SDK_SHA,
            filename: "android-sdk-aarch64.tar.xz",
            max_bytes: "304087040",
            guest_dest: "/opt/android/sdk",
            postcheck: "opt/android/sdk/platforms/android-35/android.jar",
            extractor: "/usr/bin/tar",
        }
    }
    fn ndk() -> Self {
        Self {
            label: "Android NDK",
            url: NDK_URL,
            sha256: NDK_SHA,
            filename: "android-ndk-r29-aarch64.tar.xz",
            max_bytes: "387973120",
            guest_dest: "/opt/android/ndk",
            postcheck: "opt/android/ndk/source.properties",
            extractor: "/usr/bin/tar",
        }
    }
    fn node22() -> Self {
        Self {
            label: "Node.js v22.23.5 Linux ARM64",
            url: NODE22_URL,
            sha256: NODE22_SHA,
            filename: "node-v22.23.5-linux-arm64.tar.xz",
            max_bytes: "47185920",
            guest_dest: "/opt/node-v22",
            postcheck: "opt/node-v22/bin/node",
            extractor: "/usr/bin/tar",
        }
    }
    fn gradle() -> Self {
        Self {
            label: "Gradle 8.14.3",
            url: GRADLE_URL,
            sha256: GRADLE_SHA,
            filename: "gradle-8.14.3-bin.zip",
            max_bytes: "173015040",
            guest_dest: "/opt/gradle",
            postcheck: "opt/gradle/gradle-8.14.3/bin/gradle",
            extractor: "/usr/bin/unzip",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cargo_output_accepts_custom_names_but_not_symlinks_or_ambiguity() {
        let stage = std::env::temp_dir().join(format!("apkforge-cargotest-{}", std::process::id()));
        let out = stage.join("apkforge-target/aarch64-linux-android/release");
        fs::create_dir_all(&out).unwrap();
        let old = out.join("libapkforge_project.so");
        let new = out.join("libcustom_rust_app.so");
        assert!(find_native_activity_output(&stage).is_err());
        fs::write(&old, b"old").unwrap();
        assert_eq!(find_native_activity_output(&stage).unwrap(), old);
        std::os::unix::fs::symlink(&old, &new).unwrap();
        assert_eq!(find_native_activity_output(&stage).unwrap(), old);
        fs::remove_file(&new).unwrap();
        fs::write(&new, b"new").unwrap();
        assert!(find_native_activity_output(&stage).is_err());
        fs::remove_file(&old).unwrap();
        assert_eq!(find_native_activity_output(&stage).unwrap(), new);
        fs::remove_dir_all(stage).unwrap();
    }

    #[test]
    fn all_download_sources_are_https_and_fixed_hashes() {
        assert!(RUSTUP_URL.starts_with("https://static.rust-lang.org/"));
        assert_eq!(RUSTUP_SHA.len(), 64);
        for source in [
            ArchiveTask::sdk(),
            ArchiveTask::ndk(),
            ArchiveTask::gradle(),
            ArchiveTask::node22(),
        ] {
            assert!(source.url.starts_with("https://"));
            assert_eq!(source.sha256.len(), 64);
            assert!(source.sha256.bytes().all(|c| c.is_ascii_hexdigit()));
            assert!(source.max_bytes.parse::<u64>().unwrap() > 10_000);
            assert!(source.guest_path().starts_with("/apkforge-runtime/"));
        }
    }
    #[test]
    fn no_silent_toolchain_install_when_debian_missing() {
        let home = std::env::temp_dir().join(format!("apkforge-task-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let c = PRootConfig {
            rootfs: home.join("missing"),
            proot_executable: home.join("missing-proot"),
            loader_library: home.join("missing-loader"),
            native_library_dir: home.clone(),
            runtime_dir: home.join("arm64-linux"),
            cache_dir: home.join("cache"),
            app_files_dir: home.clone(),
        };
        let mut called = false;
        assert!(
            c.install_toolchain(ToolchainTask::DebianCompilers, |_| called = true)
                .is_err()
        );
        assert!(!called);
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn guest_deadline_includes_descendants_with_open_pipes() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 8 & wait"]);
    let start = Instant::now();
    let e = bounded_run(cmd, Duration::from_millis(120)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(4));
}
