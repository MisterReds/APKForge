//! The Node executable is loaded from Android's native library directory.
//! Only data files from our signed APK are unpacked into private storage.
use crate::{Builtin, toolchain::bounded_run};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path},
    process::Command,
    time::Duration,
};

const QWEN: &str = "qwen-code-0.32.0-v1";
fn valid_inputs(dir: &Path) -> bool {
    if !["cli-entry.js", "cli.js", "package.json", "LICENSE"]
        .into_iter()
        .all(|name| fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() > 0))
        || !fs::symlink_metadata(dir.join("chunks")).is_ok_and(|m| m.is_dir())
    {
        return false;
    }
    fs::read(dir.join("package.json"))
        .ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
        .is_some_and(|json| json["name"] == "@qwen-code/qwen-code" && json["version"] == "0.32.0")
}

fn extract(input: impl Read, dir: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(input));
    let mut total = 0u64;
    for (i, item) in archive.entries()?.enumerate() {
        let mut entry = item?;
        let rel = entry.path()?.into_owned();
        total = total.saturating_add(entry.size());
        if i >= 4096
            || total > 110 * 1024 * 1024
            || entry.size() > 16 * 1024 * 1024
            || !entry.header().entry_type().is_file()
            || rel.components().any(|c| !matches!(c, Component::Normal(_)))
            || rel
                .to_str()
                .is_none_or(|s| s.contains('\\') || s.len() > 512)
            || !(rel == Path::new("LICENSE")
                || matches!(
                    rel.extension().and_then(|s| s.to_str()),
                    Some("js" | "json" | "ts" | "html" | "wasm" | "sb" | "md" | "txt")
                ))
        {
            return Err(io::Error::other("Неверное содержимое пакета Qwen Code."));
        }
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut out = fs::File::create_new(path)?;
        if io::copy(&mut entry, &mut out)? != entry.size() {
            return Err(io::Error::other("Ошибка распаковки Qwen Code."));
        }
    }
    if !valid_inputs(dir) {
        return Err(io::Error::other("Неполная поставка Qwen Code."));
    }
    Ok(())
}

impl Builtin {
    pub fn node_version(&self) -> io::Result<String> {
        let mut command = self.command("libnode.so")?;
        command.arg("--version");
        bounded_run(command, Duration::from_secs(45)).map(|s| format!("Node.js {}", s.trim()))
    }
    pub fn node_shell(&self) -> io::Result<Command> {
        let mut c = self.command("libnode.so")?;
        c.arg("-i");
        Ok(c)
    }
    pub(crate) fn qwen_entry(&self) -> std::path::PathBuf {
        self.home.join(QWEN).join("cli-entry.js")
    }
    pub fn qwen_ready(&self) -> bool {
        let dir = self.home.join(QWEN);
        fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
            && valid_inputs(&dir)
            && fs::read_to_string(dir.join(".complete")).is_ok_and(|s| s == QWEN)
    }
    pub fn install_qwen(&self, asset: impl Read) -> io::Result<()> {
        self.install_asset(QWEN, 120, || self.qwen_ready(), |dir| extract(asset, dir))
    }
    pub fn qwen(&self) -> io::Result<Command> {
        if !self.qwen_ready() {
            return Err(io::Error::other("Сначала распакуй Qwen Code."));
        }
        let mut cmd = self.command("libnode.so")?;
        cmd.arg(self.qwen_entry())
            .env("SHELL", "/system/bin/sh")
            .env("TERM", "xterm-256color")
            .env("QWEN_CODE_SKIP_UPDATE_CHECK_ONCE", "1")
            .env("NO_UPDATE_NOTIFIER", "1");
        Ok(cmd)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn temp(name: &str) -> Builtin {
        let home =
            std::env::temp_dir().join(format!("apkforge-qwen-{}-{name}", std::process::id()));
        Builtin {
            native: home.clone(),
            home,
        }
    }
    #[test]
    fn incomplete_qwen_is_not_ready() {
        let tool = temp("truncated");
        assert!(tool.install_qwen(&b"not gzip"[..]).is_err());
        assert!(!tool.qwen_ready());
        assert!(tool.qwen().is_err());
        let _ = fs::remove_dir_all(tool.home);
    }
    #[test]
    #[ignore = "set APKFORGE_QWEN_ASSET to the signed build input"]
    fn install_real_qwen() {
        let t = temp("real");
        let file = fs::File::open(std::env::var_os("APKFORGE_QWEN_ASSET").unwrap()).unwrap();
        t.install_qwen(file).unwrap();
        assert!(t.qwen_ready());
        t.install_qwen(&b""[..]).unwrap();
        let file = t.home.join(QWEN).join("cli-entry.js");
        fs::remove_file(file).unwrap();
        assert!(!t.qwen_ready());
        fs::remove_dir_all(t.home).unwrap();
    }
}
