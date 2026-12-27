//! Expose the signed Android tools by their usual names. Scripts are shell
//! initialization data only. No file in a project or writable tools directory
//! is used as a native executable.
use crate::Builtin;
use std::os::unix::fs::symlink;
use std::{fs, io, path::PathBuf, process::Command};

const TOOLS: &[(&str, &str)] = &[
    ("rustc", "librustc.so"),
    ("ld.lld", "liblld.so"),
    ("node", "libnode.so"),
    ("qjs", "libquickjs.so"),
    ("codex", "libcodex.so"),
];
const INIT: &str = r#"PS1='forge $ '
rustc() {
    if [ -r "$APKFORGE_SYSROOT/.complete" ]; then
        command rustc --sysroot "$APKFORGE_SYSROOT" "$@"
    else
        command rustc "$@"
    fi
}
qwen() {
    if [ ! -r "$APKFORGE_QWEN" ]; then
        echo 'Сначала нажми «Подготовить для терминала» в Linux.'
        return 1
    fi
    HOME="$APKFORGE_QWEN_HOME" QWEN_CODE_SKIP_UPDATE_CHECK_ONCE=1 node "$APKFORGE_QWEN" "$@"
}
printf '%s\n' 'APKForge  |  node  qjs  rustc  ld.lld  codex  qwen'
"#;
impl Builtin {
    /// Native library paths change when Android replaces the APK. Refresh
    /// links without modifying a user's normal files or shell preferences.
    pub fn bin_dir(&self) -> io::Result<PathBuf> {
        let bin = self.home.join("bin");
        crate::builtin::safe_dir(&self.home)?;
        crate::builtin::safe_dir(&bin)?;
        for &(name, lib) in TOOLS {
            let path = self.native.join(lib);
            let link = bin.join(name);
            if let Ok(m) = fs::symlink_metadata(&link) {
                if !m.is_symlink() {
                    return Err(io::Error::other("Неожиданный файл в каталоге команд."));
                }
                if fs::read_link(&link)? == path && path.is_file() {
                    continue;
                }
                fs::remove_file(&link)?;
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                symlink(&path, &link)?;
            }
        }
        Ok(bin)
    }
    pub fn init_shell(&self, cmd: &mut Command, home: &std::path::Path) -> io::Result<()> {
        let startup = self.home.join("android-shell.rc");
        let staging = self.home.join(".android-shell.tmp");
        if fs::symlink_metadata(&staging).is_ok() {
            fs::remove_file(&staging)?;
        }
        use io::Write;
        let mut file = fs::File::create_new(&staging)?;
        file.write_all(INIT.as_bytes())?;
        fs::rename(staging, &startup)?;
        let qwen_home = home.join("local-qwen");
        crate::builtin::safe_dir(&qwen_home)?;
        cmd.env("ENV", startup)
            .env("APKFORGE_SYSROOT", self.sysroot())
            .env("APKFORGE_QWEN", self.qwen_entry())
            .env("APKFORGE_QWEN_HOME", qwen_home);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_follow_the_installed_apk() {
        let home = std::env::temp_dir().join(format!("apkforge-commands-{}", std::process::id()));
        let mut tools = Builtin {
            native: home.join("v1"),
            home,
        };
        fs::create_dir_all(&tools.native).unwrap();
        let a = tools.native.join("libnode.so");
        fs::write(&a, "v1").unwrap();
        let bin = tools.bin_dir().unwrap();
        assert_eq!(fs::read_link(bin.join("node")).unwrap(), a);
        tools.native = tools.home.join("v2");
        fs::create_dir_all(&tools.native).unwrap();
        let b = tools.native.join("libnode.so");
        fs::write(&b, "v2").unwrap();
        tools.bin_dir().unwrap();
        assert_eq!(fs::read_link(bin.join("node")).unwrap(), b);
        fs::remove_file(bin.join("node")).unwrap();
        fs::write(bin.join("node"), "mine").unwrap();
        assert!(tools.bin_dir().is_err());
        assert_eq!(fs::read_to_string(bin.join("node")).unwrap(), "mine");
        fs::remove_dir_all(tools.home).unwrap();
    }
}
