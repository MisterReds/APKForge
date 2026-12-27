//! Native compilers are APK-installed libraries. Only non-executable link
//! inputs and Rust metadata are unpacked into private app storage.
use crate::toolchain::{bounded_run, require_free};
use apkforge_core::LocalCrate;
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Duration,
};

static INSTALL: Mutex<()> = Mutex::new(());
const SDK: &str = "rust-1.100.1-ndk29-api26-v1";
const TARGET: &str = "aarch64-linux-android";

#[derive(Clone)]
pub struct Builtin {
    pub native: PathBuf,
    pub home: PathBuf,
}

pub(crate) fn safe_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::other("Неверная папка инструментов"));
    }
    Ok(())
}
fn unpack(reader: impl Read, dir: &Path) -> io::Result<()> {
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    let mut bytes = 0u64;
    let mut files = 0;
    for item in ar.entries()? {
        let mut file = item?;
        let rel = file.path()?.into_owned();
        let is_lib = rel.parent() == Some(Path::new("lib/rustlib/aarch64-linux-android/lib"));
        let is_link = rel.parent() == Some(Path::new("link"));
        let ext = rel.extension().and_then(|v| v.to_str()).unwrap_or_default();
        if !file.header().entry_type().is_file()
            || rel.components().any(|c| !matches!(c, Component::Normal(_)))
            || !(is_lib && matches!(ext, "rlib" | "rmeta")
                || is_link && matches!(ext, "o" | "so" | "a"))
        {
            return Err(io::Error::other("Некорректный файл среды Rust"));
        }
        files += 1;
        bytes = bytes.saturating_add(file.size());
        if bytes > 180 * 1024 * 1024 || files > 256 {
            return Err(io::Error::other("Превышен размер среды Rust"));
        }
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut entry = fs::File::create_new(&path)?;
        if io::copy(&mut file, &mut entry)? != file.size() {
            return Err(io::Error::other("Неполная распаковка среды Rust"));
        }
    }
    if !valid_inputs(dir) {
        return Err(io::Error::other("Неполная поставка библиотек Rust"));
    }
    Ok(())
}
fn valid_inputs(dir: &Path) -> bool {
    [
        "link/libandroid.so",
        "link/libc.so",
        "link/crtbegin_so.o",
        "link/crtend_so.o",
        "link/libunwind.a",
        "link/libclang_rt.builtins.a",
        "lib/rustlib/aarch64-linux-android/lib/libcore-79ca6c91810d9513.rmeta",
        "lib/rustlib/aarch64-linux-android/lib/libstd-cc4d9b8d1421c1dd.rlib",
    ]
    .into_iter()
    .all(|name| fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() > 0))
}
impl Builtin {
    pub fn sysroot(&self) -> PathBuf {
        self.home.join(SDK)
    }
    pub fn ready(&self) -> bool {
        let root = self.sysroot();
        fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir())
            && valid_inputs(&root)
            && fs::read_to_string(root.join(".complete")).is_ok_and(|s| s == SDK)
    }
    pub fn install(&self, input: impl Read) -> io::Result<()> {
        self.install_asset(SDK, 180, || self.ready(), |dir| unpack(input, dir))
    }
    pub(crate) fn install_asset(
        &self,
        name: &'static str,
        space: u64,
        ready: impl FnOnce() -> bool,
        extract: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let _lock = INSTALL
            .lock()
            .map_err(|_| io::Error::other("Установка была прервана"))?;
        if ready() {
            return Ok(());
        }
        safe_dir(&self.home)?;
        require_free(&self.home, space)?;
        let target = self.home.join(name);
        let tmp = self.home.join(format!(".{name}.new"));
        // Only a previously interrupted copy of the same signed asset.
        if fs::symlink_metadata(&tmp).is_ok() {
            fs::remove_dir_all(&tmp)?;
        }
        fs::create_dir(&tmp)?;
        let result = (|| {
            extract(&tmp)?;
            fs::write(tmp.join(".complete"), name)?;
            if fs::symlink_metadata(&target).is_ok() {
                if !fs::symlink_metadata(&target)?.is_dir() {
                    return Err(io::Error::other("Небезопасный путь инструментов"));
                }
                fs::remove_dir_all(&target)?;
            }
            fs::rename(&tmp, &target)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(tmp);
        }
        result
    }

    pub(crate) fn command(&self, name: &str) -> io::Result<Command> {
        let exe = self.native.join(name);
        if !fs::symlink_metadata(&exe).is_ok_and(|m| m.is_file()) {
            return Err(io::Error::other(format!(
                "В APK нет {name}. Переустанови полную сборку."
            )));
        }
        let temp = self.home.join("tmp");
        safe_dir(&self.home)?;
        safe_dir(&temp)?;
        let mut cmd = Command::new(exe);
        // ELF RUNPATH is $ORIGIN. Avoid changing the system linker's search
        // path in the Android process or the ABI translator.
        cmd.env_clear()
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("TMPDIR", temp)
            .env("ANDROID_ROOT", "/system")
            .env("PATH", "/system/bin:/system/xbin")
            .env("LANG", "C.UTF-8");
        Ok(cmd)
    }

    pub fn rust_version(&self) -> io::Result<String> {
        let mut c = self.command("librustc.so")?;
        c.arg("--version");
        bounded_run(c, Duration::from_secs(75)).map(|t| t.trim().to_owned())
    }
    pub fn linker_version(&self) -> io::Result<String> {
        let mut c = self.command("liblld.so")?;
        c.args(["-flavor", "gnu", "--version"]);
        bounded_run(c, Duration::from_secs(50)).map(|t| t.trim().to_owned())
    }
    pub fn js(&self, script: &str) -> io::Result<String> {
        if script.len() > 65536 || script.contains('\0') {
            return Err(io::Error::other(
                "Для выполнения доступно до 64 КБ JavaScript",
            ));
        }
        let mut c = self.command("libquickjs.so")?;
        c.args(["--memory-limit", "67108864", "-e", script]);
        bounded_run(c, Duration::from_secs(20))
    }
    pub fn js_shell(&self) -> io::Result<Command> {
        self.command("libquickjs.so")
    }
    pub fn compile(&self, stage: &Path, units: &[LocalCrate]) -> io::Result<()> {
        if !self.ready() {
            return Err(io::Error::other("Библиотеки Rust ещё не установлены"));
        }
        if units.is_empty() || units.len() > 24 {
            return Err(io::Error::other("Пустой или слишком сложный проект"));
        }
        let lib = self.sysroot();
        let link = lib.join("link");
        let linker = self.native.join("liblld.so");
        let out = stage.join(".apkforge-objects");
        fs::create_dir(&out)?;
        let mut outputs = Vec::<PathBuf>::new();
        for (i, unit) in units.iter().enumerate() {
            let main = i + 1 == units.len();
            let mut c = self.command("librustc.so")?;
            c.current_dir(stage)
                .env("CARGO_MANIFEST_DIR", stage.join(&unit.directory))
                .env("CARGO_PKG_VERSION", &unit.version)
                .env("CARGO_PKG_NAME", &unit.package)
                .env("CARGO_CRATE_NAME", &unit.name)
                .arg("--sysroot")
                .arg(&lib)
                .args(["--target", TARGET])
                .arg(format!("--edition={}", unit.edition))
                .args([
                    "--crate-type",
                    if main { "cdylib" } else { "rlib" },
                    "--crate-name",
                    &unit.name,
                ])
                .arg(&unit.entry)
                .arg(format!("--remap-path-prefix={}=/project", stage.display()))
                .arg(format!("--remap-path-prefix={}=/toolchain", lib.display()))
                .args([
                    "-C",
                    "panic=abort",
                    "-C",
                    "opt-level=s",
                    "-C",
                    "strip=symbols",
                    "-C",
                    "codegen-units=1",
                ])
                .arg("-L")
                .arg(format!("dependency={}", out.display()));
            for (alias, index) in &unit.dependencies {
                let dep = outputs
                    .get(*index)
                    .ok_or_else(|| io::Error::other("Порядок зависимостей нарушен"))?;
                c.arg("--extern").arg(format!("{alias}={}", dep.display()));
            }
            let output = if main {
                c.arg("-C")
                    .arg(format!("linker={}", linker.display()))
                    .args(["-C", "linker-flavor=ld.lld", "-L"])
                    .arg(format!("native={}", link.display()));
                for arg in [
                    link.join("crtbegin_so.o").display().to_string(),
                    "-z".into(),
                    "max-page-size=16384".into(),
                    "-z".into(),
                    "common-page-size=16384".into(),
                    "-soname=libforge_project.so".into(),
                    "--no-undefined".into(),
                    "-lunwind".into(),
                    "-lclang_rt.builtins".into(),
                    link.join("crtend_so.o").display().to_string(),
                ] {
                    c.arg("-C").arg(format!("link-arg={arg}"));
                }
                stage.join("libforge_project.so")
            } else {
                c.arg("-C").arg(format!("metadata=local{i}"));
                out.join(format!("lib{}-{i}.rlib", unit.name))
            };
            c.arg("-o").arg(&output);
            bounded_run(c, Duration::from_secs(240))
                .map_err(|e| io::Error::other(format!("{} · {e}", unit.name)))?;
            if !fs::symlink_metadata(&output)?.is_file() {
                return Err(io::Error::other("Компилятор не создал библиотеку"));
            }
            outputs.push(output);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn broken_assets_not_marked_ready() {
        let home = std::env::temp_dir().join(format!("apkforge-tools-{}", std::process::id()));
        let tools = Builtin {
            native: home.join("missing"),
            home,
        };
        assert!(!tools.ready());
        assert!(tools.rust_version().is_err());
        assert!(tools.install(&b"broken"[..]).is_err());
        assert!(!tools.sysroot().exists());
        fs::remove_dir_all(&tools.home).unwrap();
    }
    #[test]
    #[ignore = "requires the signed APK build inputs"]
    fn install_actual_sysroot_twice() {
        let home = std::env::temp_dir().join(format!("apkforge-sdk-test-{}", std::process::id()));
        let tools = Builtin {
            native: home.join("missing"),
            home,
        };
        let asset = std::env::var("APKFORGE_RUST_ASSET").unwrap();
        tools.install(fs::File::open(&asset).unwrap()).unwrap();
        assert!(tools.ready());
        tools.install(&b""[..]).unwrap();
        assert!(tools.ready());
        fs::remove_dir_all(&tools.home).unwrap();
    }
}
