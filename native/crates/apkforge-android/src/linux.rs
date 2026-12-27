//! Android tools remain available independently of the optional Debian guest.
use super::{ForgeApp, Tab, design, egui};
use apkforge_runtime::{InstallPlan, PRootConfig, ToolchainTask as Task};
use std::{
    sync::mpsc::{self, Receiver},
    time::Duration,
};

enum Update {
    Progress(String),
    Version(Task, Result<String, String>),
    Done(Result<String, String>),
}
#[derive(Default)]
pub(super) struct Linux {
    job: Option<Receiver<Update>>,
    versions: Vec<(Task, Result<String, String>)>,
    plan: Option<InstallPlan>,
    status: String,
    error: bool,
    began: f64,
    support: Option<Result<(), String>>,
}

impl Linux {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub(super) fn tick(&mut self, ctx: &egui::Context, notice: &mut String) {
        let Some(rx) = &self.job else {
            return;
        };
        for _ in 0..20 {
            let next = match rx.try_recv() {
                Ok(evt) => evt,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Update::Done(Err("Проверка или установка прервана.".into()))
                }
            };
            match next {
                Update::Progress(msg) => self.status = msg,
                Update::Version(task, result) => {
                    self.versions.retain(|(k, _)| *k != task);
                    self.versions.push((task, result));
                }
                Update::Done(result) => {
                    self.job = None;
                    self.error = result.is_err();
                    self.status = result.unwrap_or_else(|e| e);
                    *notice = self.status.clone();
                    ctx.request_repaint();
                    return;
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(275));
    }
    fn run(&mut self, ctx: &egui::Context, cfg: PRootConfig, plan: Option<InstallPlan>) {
        self.began = ctx.input(|i| i.time);
        self.status = "Подготовка…".into();
        self.error = false;
        self.versions.clear();
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let send = |update| {
                let _ = tx.send(update);
                repaint.request_repaint();
            };
            let result = if let Some(plan) = plan {
                let checked = plan
                    .execute(&cfg, |message| send(Update::Progress(message)))
                    .map_err(|e| e.to_string());
                if let Ok(version) = &checked {
                    send(Update::Version(plan.target, Ok(version.clone())));
                }
                checked
                    .map(|s| format!("{} · {s}", plan.target.name()))
                    .map_err(|e| format!("Установка {} прервана. {e}", plan.target.name()))
            } else {
                let mut failed = false;
                let mut total = 0;
                for task in Task::DISPLAY {
                    if task != Task::Debian && !task.files_present(&cfg.rootfs) {
                        continue;
                    }
                    send(Update::Progress(format!(
                        "Проверяю запуск · {}",
                        task.name()
                    )));
                    let check = cfg.check_tool(task).map_err(|e| e.to_string());
                    failed |= check.is_err();
                    total += 1;
                    send(Update::Version(task, check));
                    if failed && task == Task::Debian {
                        break;
                    }
                }
                if failed {
                    Err("Некоторые программы не запустились. Посмотри результаты проверки.".into())
                } else {
                    Ok(format!("Успешно проверено программ · {total}"))
                }
            };
            send(Update::Done(result));
        });
    }
}
impl ForgeApp {
    fn launch_debian(&mut self) {
        if self.dirty {
            self.status = "Перед открытием терминала сохрани файл.".into();
            return;
        }
        let outcome = (|| -> Result<_, String> {
            let cfg = self.proot_config()?;
            let mut workspace = None;
            if let Some(p) = self.project.as_ref().filter(|p| !p.legacy) {
                let store = self.store.as_ref().ok_or("Нет доступа к проекту")?;
                store
                    .checkpoint(&p.id, "Перед терминалом Debian")
                    .map_err(|e| e.to_string())?;
                workspace = Some(store.workspace_root().join("projects").join(&p.id));
            }
            let command=cfg.prepare([
                "/usr/bin/env","-i",
                "PATH=/opt/node-v22/bin:/opt/gradle/gradle-8.14.3/bin:/root/.cargo/bin:/opt/android/sdk/platform-tools:/usr/local/bin:/usr/bin:/bin",
                "HOME=/root","LANG=C.UTF-8","TERM=xterm-256color","USER=root",
                "ANDROID_HOME=/opt/android/sdk","ANDROID_SDK_ROOT=/opt/android/sdk",
                "ANDROID_NDK_HOME=/opt/android/ndk","/bin/bash","-i"
            ],workspace.as_deref()).map_err(|e|e.to_string())?;
            apkforge_runtime::TerminalSession::start(command).map_err(|e| e.to_string())
        })();
        self.cli_mode = "debian";
        self.terminal_screen.clear();
        self.terminal_command.clear();
        match outcome {
            Ok(session) => {
                self.terminal = Some(session);
                self.terminal_status = "Терминал Debian ARM64".into();
            }
            Err(e) => self.terminal_status = format!("Не удалось запустить Debian. {e}"),
        }
    }
    fn linux_start(&mut self, ui: &mut egui::Ui, plan: Option<InstallPlan>) {
        #[cfg(feature = "native-html-build")]
        if self.native_build.is_some() {
            self.status = "Дождись завершения сборки.".into();
            return;
        }
        if self.linux.busy() || self.terminal.is_some() {
            self.status = "Дождись завершения текущей задачи.".into();
            return;
        }
        match self.proot_config() {
            Ok(cfg) => self.linux.run(ui.ctx(), cfg, plan),
            Err(e) => self.status = e,
        }
    }
    pub(super) fn render_linux(&mut self, ui: &mut egui::Ui) {
        ui.heading("Инструменты");
        if self.terminal.is_some() || !self.terminal_status.is_empty() {
            if matches!(
                self.cli_mode,
                "shell" | "debian" | "node" | "js" | "qwen" | ""
            ) {
                self.console(ui);
            } else if ui.button("Вернуться к агенту").clicked() {
                self.tab = Tab::Agents;
            }
            return;
        }
        if self.linux.busy() {
            design::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let elapsed = (ui.input(|i| i.time) - self.linux.began).max(0.) as u32;
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.strong(format!("Debian · {}:{:02}", elapsed / 60, elapsed % 60));
                });
                ui.label(&self.linux.status);
                design::hint(ui, "Не закрывай APKForge до завершения операции.");
            });
            return;
        }
        let files = self.private_files_path();
        let root = files.join("arm64-linux/rootfs");
        if let Some(plan) = self.linux.plan.clone() {
            let title = plan.target.name();
            design::section(ui, title);
            design::hint(ui, plan.target.description());
            ui.add_space(4.);
            ui.strong("Этапы установки");
            for (i, task) in plan.steps.iter().enumerate() {
                ui.label(format!(
                    "{}. {} · от {} МБ",
                    i + 1,
                    task.name(),
                    task.min_disk_mib()
                ));
            }
            if let Ok(space) = apkforge_runtime::available_mib(&files) {
                ui.label(format!("Свободно · {space} МБ"));
            }
            design::hint(
                ui,
                "Указано минимальное свободное место перед каждым этапом. Общий объём зависит от пакетов. Потребуется интернет.",
            );
            if plan.steps.contains(&Task::Debian) {
                ui.label("Загрузка Debian · 27 МБ. Проверю SHA-256 и запуск гостевой системы.");
            }
            ui.colored_label(design::ORANGE,"Установщики и скрипты пакетов работают с правами APKForge. Используй доверенные источники.");
            if design::action(ui, "Начать установку", true).clicked() {
                self.linux.plan = None;
                self.linux_start(ui, Some(plan));
            }
            if design::action(ui, "Отмена", false).clicked() {
                self.linux.plan = None;
            }
            return;
        }
        self.local_tools(ui);
        if design::action(ui, "Открыть терминал Android", false).clicked() {
            self.begin_local("shell");
            return;
        }
        design::hint(
            ui,
            "В терминале доступны node, qjs, rustc, ld.lld, codex и qwen. Команды работают с правами APKForge в папке открытого проекта.",
        );
        ui.add_space(6.);
        design::section(ui, "Debian ARM64");
        design::hint(
            ui,
            "Дополнительно для Cargo, Gradle и команд Linux. Для встроенной сборки и Codex скачивать Debian не нужно.",
        );
        if let Err(e) = self
            .linux
            .support
            .get_or_insert_with(|| PRootConfig::supported_host().map_err(|e| e.to_string()))
        {
            ui.colored_label(design::ORANGE, e.as_str());
            return;
        }
        if !self.linux.status.is_empty() {
            ui.colored_label(
                if self.linux.error {
                    egui::Color32::LIGHT_RED
                } else {
                    design::GREEN
                },
                &self.linux.status,
            );
        }
        let present = Task::Debian.files_present(&root);
        if present {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Проверить запуск").clicked() {
                    self.linux_start(ui, None);
                }
                if ui.button("Терминал Debian").clicked() {
                    self.launch_debian();
                }
            });
            design::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                for task in Task::DISPLAY {
                    if let Some((_, result)) = self.linux.versions.iter().find(|(t, _)| *t == task)
                    {
                        ui.strong(task.name());
                        match result {
                            Ok(version) => {
                                ui.colored_label(design::GREEN, version);
                            }
                            Err(e) => {
                                ui.colored_label(egui::Color32::LIGHT_RED, e);
                            }
                        }
                    } else if task.files_present(&root) {
                        ui.label(format!("{} · есть файлы", task.name()));
                    }
                }
            });
        } else {
            if design::action(ui, "Установить Debian", false).clicked() {
                self.linux.plan = Some(InstallPlan::new(&root, Task::Debian));
            }
            design::hint(
                ui,
                "Можно также передать поддерживаемый архив Debian через «Поделиться».",
            );
        }
        ui.add_space(5.);
        ui.strong("Установить с зависимостями");
        design::hint(
            ui,
            "Выбери нужную программу. Перед установкой появится список загрузок.",
        );
        ui.horizontal_wrapped(|ui| {
            for task in [
                Task::QwenCli,
                Task::Node22,
                Task::DebianCompilers,
                Task::ModernGradle,
                Task::AndroidSdk,
                Task::AndroidNdk,
                Task::RustAndroidTarget,
            ] {
                let label = if task.files_present(&root) {
                    format!("Обновить · {}", task.name())
                } else {
                    task.name().to_owned()
                };
                if ui.button(label).clicked() {
                    self.linux.plan = Some(InstallPlan::new(&root, task));
                }
            }
        });
        ui.collapsing("Дополнительные пакеты", |ui| {
            for task in [Task::Utilities, Task::CodexCli] {
                if ui.button(task.name()).clicked() {
                    self.linux.plan = Some(InstallPlan::new(&root, task));
                }
            }
        });
        design::hint(
            ui,
            "Debian работает через PRoot с правами APKForge. Возможность запуска зависит от прошивки Android.",
        );
        if self.linux.plan.is_some() || self.linux.busy() {
            ui.scroll_to_cursor(Some(egui::Align::Min));
            ui.ctx().request_repaint();
        }
    }
}
