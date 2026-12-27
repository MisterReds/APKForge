//! On-demand Linux prerequisites. Detect downloaded files separately from
//! a successful command executed inside the guest.
use crate::{PRootConfig, ToolchainTask as Task};
use std::{fs, io, path::Path};

#[derive(Clone, Debug)]
pub struct InstallPlan {
    pub target: Task,
    pub steps: Vec<Task>,
}

impl Task {
    pub const DISPLAY: [Self; 10] = [
        Self::Debian,
        Self::Utilities,
        Self::DebianCompilers,
        Self::Node22,
        Self::QwenCli,
        Self::CodexCli,
        Self::AndroidSdk,
        Self::AndroidNdk,
        Self::RustAndroidTarget,
        Self::ModernGradle,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Debian => "Debian ARM64",
            Self::Utilities => "Git, curl и архивы",
            Self::DebianCompilers => "Компиляторы и JDK",
            Self::AndroidSdk => "Android SDK",
            Self::AndroidNdk => "Android NDK",
            Self::ModernGradle => "Gradle",
            Self::RustAndroidTarget => "Cargo для Android",
            Self::Node22 => "Node.js 22",
            Self::QwenCli => "Qwen Code",
            Self::CodexCli => "Codex для Debian",
        }
    }
    // Debian alternatives are often absolute symlinks. The app must not
    // follow them in the Android filesystem: actually run them via PRoot.
    pub fn files_present(self, root: &Path) -> bool {
        let paths: &[&str] = match self {
            Self::Debian => &[".apkforge-ready", "usr/bin/bash", "usr/bin/true"],
            Self::Utilities => &[
                "usr/bin/curl",
                "usr/bin/git",
                "usr/bin/xz",
                "usr/bin/unzip",
                "etc/ssl/certs/ca-certificates.crt",
            ],
            Self::DebianCompilers => &[
                "usr/bin/rustc",
                "usr/bin/cargo",
                "usr/bin/javac",
                "usr/bin/clang",
                "usr/bin/python3",
                "usr/bin/curl",
                "usr/bin/unzip",
                "usr/bin/xz",
            ],
            Self::AndroidSdk => &[
                "opt/android/sdk/platforms/android-35/android.jar",
                "opt/android/sdk/build-tools/37.0.0/lib/d8.jar",
            ],
            Self::AndroidNdk => &[
                "opt/android/ndk/source.properties",
                "opt/android/ndk/toolchains/llvm/prebuilt",
            ],
            Self::ModernGradle => &["opt/gradle/gradle-8.14.3/bin/gradle"],
            Self::RustAndroidTarget => &[
                "root/.cargo/bin/cargo",
                "root/.cargo/bin/cargo-ndk",
                "root/.cargo/bin/rustup",
            ],
            Self::Node22 => &["opt/node-v22/bin/node", "opt/node-v22/bin/npm"],
            Self::CodexCli => &["opt/node-v22/bin/codex"],
            Self::QwenCli => &["opt/node-v22/bin/qwen"],
        };
        paths
            .iter()
            .all(|rel| fs::symlink_metadata(root.join(rel)).is_ok())
    }
    fn stages(self) -> &'static [Self] {
        use Task::*;
        match self {
            Debian => &[Debian],
            Utilities => &[Debian, Utilities],
            DebianCompilers => &[Debian, DebianCompilers],
            AndroidSdk => &[Debian, DebianCompilers, AndroidSdk],
            AndroidNdk => &[Debian, DebianCompilers, AndroidSdk, AndroidNdk],
            RustAndroidTarget => &[
                Debian,
                DebianCompilers,
                AndroidSdk,
                AndroidNdk,
                RustAndroidTarget,
            ],
            ModernGradle => &[Debian, DebianCompilers, ModernGradle],
            Node22 => &[Debian, Utilities, Node22],
            QwenCli => &[Debian, Utilities, Node22, QwenCli],
            CodexCli => &[Debian, Utilities, Node22, CodexCli],
        }
    }
}
impl InstallPlan {
    pub fn new(root: &Path, target: Task) -> Self {
        let steps = target
            .stages()
            .iter()
            .copied()
            .filter(|t| !t.files_present(root) || (*t == target && *t != Task::Debian))
            .collect();
        Self { target, steps }
    }
    pub fn minimum_mib(&self) -> u64 {
        self.steps
            .iter()
            .map(|t| t.min_disk_mib())
            .max()
            .unwrap_or_default()
    }
    pub fn execute(&self, cfg: &PRootConfig, mut tell: impl FnMut(String)) -> io::Result<String> {
        PRootConfig::supported_host()?;
        if self.steps != Self::new(&cfg.rootfs, self.target).steps {
            return Err(io::Error::other(
                "Состояние инструментов изменилось. Проверь список ещё раз.",
            ));
        }
        let mut last = None;
        for (i, &step) in self.steps.iter().enumerate() {
            let prefix = format!("{} из {} · {}", i + 1, self.steps.len(), step.name());
            tell(format!("{prefix}\nПодготовка…"));
            cfg.install_toolchain(step, |msg| tell(format!("{prefix}\n{msg}")))?;
            tell(format!("{prefix}\nПроверяю запуск…"));
            last = Some(cfg.check_tool(step)?);
        }
        match last {
            Some(version) => Ok(version),
            None => cfg.check_tool(self.target),
        }
    }
}
impl PRootConfig {
    pub fn check_tool(&self, task: Task) -> io::Result<String> {
        use Task::*;
        if task == Debian {
            self.probe_guest_execution()?;
        }
        let mut args = vec![
            "/usr/bin/env",
            "-i",
            "HOME=/root",
            "LANG=C.UTF-8",
            "TERM=dumb",
            "PATH=/opt/node-v22/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
            "ANDROID_HOME=/opt/android/sdk",
            "ANDROID_NDK_HOME=/opt/android/ndk",
            "NPM_CONFIG_UPDATE_NOTIFIER=false",
        ];
        let executable;
        let clang;
        args.extend_from_slice(match task {
            Debian => &["/bin/bash", "--version"],
            Utilities => &["/usr/bin/git", "--version"],
            DebianCompilers => &["/usr/bin/javac", "-version"],
            AndroidSdk => &[
                "/usr/bin/java",
                "-cp",
                "/opt/android/sdk/build-tools/37.0.0/lib/d8.jar",
                "com.android.tools.r8.D8",
                "--version",
            ],
            AndroidNdk => {
                executable = self.ndk_linker()?;
                clang = [executable.as_str(), "--version"];
                &clang
            }
            ModernGradle => &[
                "/opt/gradle/gradle-8.14.3/bin/gradle",
                "--offline",
                "--no-daemon",
                "--version",
            ],
            RustAndroidTarget => &["/root/.cargo/bin/cargo-ndk", "--version"],
            Node22 => &["/opt/node-v22/bin/node", "--version"],
            CodexCli => &["/opt/node-v22/bin/codex", "--version"],
            QwenCli => &["/opt/node-v22/bin/qwen", "--version"],
        });
        let output = self.run_guest(&args, 90)?;
        let line = output
            .lines()
            .map(str::trim)
            .find(|l| {
                !l.is_empty() && !l.starts_with(['-', '[']) && l.bytes().any(|b| b.is_ascii_digit())
            })
            .unwrap_or("запуск проверен");
        Ok(line.chars().filter(|c| !c.is_control()).take(105).collect())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qwen_does_not_require_an_android_build_system() {
        let root = std::env::temp_dir().join(format!("apkforge-plan-{}", std::process::id()));
        let task = Task::QwenCli;
        let plan = InstallPlan::new(&root, task);
        assert_eq!(
            plan.steps,
            [Task::Debian, Task::Utilities, Task::Node22, task]
        );
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        for f in [".apkforge-ready", "usr/bin/bash", "usr/bin/true"] {
            fs::write(root.join(f), b"file").unwrap();
        }
        assert_eq!(
            InstallPlan::new(&root, task).steps,
            [Task::Utilities, Task::Node22, task]
        );
        assert!(InstallPlan::new(&root, Task::Debian).steps.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cargo_plan_contains_required_ndk_before_target() {
        let plan = InstallPlan::new(Path::new("/nonexistent/apkforge"), Task::RustAndroidTarget);
        assert_eq!(
            plan.steps,
            [
                Task::Debian,
                Task::DebianCompilers,
                Task::AndroidSdk,
                Task::AndroidNdk,
                Task::RustAndroidTarget
            ]
        );
        assert_eq!(plan.minimum_mib(), 3000);
    }
}
