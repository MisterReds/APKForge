use super::{ForgeApp, Tab, android_preview, android_proot, design, egui};
use apkforge_runtime::{TerminalEvent, TerminalSession};
use std::{fs, process::Command};

impl ForgeApp {
    fn native_session(&self, mode: &str) -> Result<TerminalSession, String> {
        let files = self.private_files_path();
        let home = files.join("local-cli");
        let tmp = files.join("local-tmp");
        let state = home.join(".codex");
        for dir in [&home, &tmp, &state] {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut cwd = home.clone();
        if matches!(mode, "codex" | "shell") {
            if self.dirty {
                return Err("Сохрани изменения в редакторе.".into());
            }
            if let Some(p) = self.project.as_ref().filter(|p| !p.legacy) {
                let store = self.store.as_ref().ok_or("Хранилище недоступно")?;
                store
                    .snapshot_native(&p.id, "Перед запуском терминала")
                    .map_err(|e| format!("Ошибка снимка: {e}"))?;
                cwd = store.workspace_root().join("projects").join(&p.id);
            } else if mode == "codex" {
                return Err(
                    "Выбери проект на вкладке «Проекты». Для входа проект не нужен.".into(),
                );
            }
        }
        let mut command = if mode == "shell" {
            let mut c = Command::new("/system/bin/sh");
            c.arg("-i");
            c
        } else {
            let app = self
                .android_app
                .as_ref()
                .ok_or("Android Activity недоступна")?;
            let native = android_proot::native_libraries(app).map_err(|e| e.to_string())?;
            let exe = native.join("libcodex.so");
            if !exe.is_file() {
                return Err("Эта сборка APKForge не содержит Codex для Android.".into());
            }
            let cert = home.join("ca-bundle.crt");
            let temp = home.join("ca-bundle.tmp");
            let _ = fs::remove_file(&temp);
            use std::io::Write;
            let mut file = fs::File::create_new(&temp).map_err(|e| e.to_string())?;
            file.write_all(include_bytes!("codex-ca.crt"))
                .and_then(|_| fs::rename(&temp, &cert))
                .map_err(|e| e.to_string())?;
            let mut c = Command::new(exe);
            c.env("LD_LIBRARY_PATH", &native)
                .env("SSL_CERT_FILE", &cert)
                .env("CODEX_CA_CERTIFICATE", &cert)
                .env("CODEX_HOME", state);
            match mode {
                "login" => {
                    c.args(["login", "--device-auth"]);
                }
                "status" => {
                    c.args(["login", "status"]);
                }
                "logout" => {
                    c.arg("logout");
                }
                "codex" => {
                    c.arg("--no-alt-screen");
                }
                _ => return Err("Неизвестная команда".into()),
            }
            c
        };
        command
            .current_dir(cwd)
            .env("HOME", home)
            .env("SHELL", "/system/bin/sh")
            .env("PATH", "/system/bin:/system/xbin")
            .env("TMPDIR", tmp)
            .env("LANG", "C.UTF-8")
            .env("TERM", "xterm-256color");
        TerminalSession::start(command).map_err(|e| format!("Не удалось запустить {mode}: {e}"))
    }
    pub(super) fn begin_local(&mut self, mode: &'static str) {
        if self.terminal.is_some() {
            self.status = "Сначала закрой открытый терминал.".into();
            return;
        }
        self.terminal_screen.clear();
        self.terminal_command.clear();
        self.terminal_status.clear();
        self.cli_mode = mode;
        self.status.clear();
        match self.native_session(mode) {
            Ok(s) => {
                self.terminal = Some(s);
                self.preview = None;
                self.status.clear();
                self.terminal_status = match mode {
                    "login" => "Запрашиваю код входа у OpenAI…",
                    "shell" => "Терминал Android",
                    "codex" => "Codex CLI",
                    "logout" => "Выход из Codex…",
                    _ => "Проверяю вход…",
                }
                .into()
            }
            Err(e) => {
                self.terminal_status = e;
                self.cli_mode = "";
            }
        }
    }
    pub(super) fn console(&mut self, ui: &mut egui::Ui) {
        let mut finished = false;
        if let Some(session) = &self.terminal {
            for _ in 0..8 {
                match session.try_event() {
                    Some(TerminalEvent::Screen(s)) => self.terminal_screen = s,
                    Some(TerminalEvent::Error(e)) => self.terminal_status = e,
                    Some(TerminalEvent::Exited(code)) => {
                        self.terminal_status = match (self.cli_mode, code) {
                            ("login", Some(0)) => {
                                "Вход выполнен. Открой проект и запусти Codex.".into()
                            }
                            ("login", _) => {
                                "Вход не завершён. Проверь доступ к OpenAI и повтори попытку."
                                    .into()
                            }
                            ("status", Some(0)) => "Вход выполнен".into(),
                            ("status", _) => "Не удалось подтвердить вход".into(),
                            ("logout", Some(0)) => "Выполнен выход".into(),
                            (_, Some(0)) => "Сеанс завершён".into(),
                            (_, Some(n)) => format!("Процесс завершился с кодом {n}"),
                            _ => "Процесс остановлен".into(),
                        };
                        if self.cli_mode == "login" && code == Some(0) {
                            self.terminal_screen.clear()
                        }
                        finished = true;
                        break;
                    }
                    None => break,
                }
            }
        }
        if finished {
            self.terminal = None;
        }
        let login = self.cli_mode == "login";
        let has_code = login
            && self.terminal.is_some()
            && self
                .terminal_screen
                .contains("auth.openai.com/codex/device");
        if has_code {
            ui.label("Введи код из терминала на странице OpenAI. Никому его не отправляй.");
            if design::action(ui, "Открыть страницу входа", true).clicked() {
                if let Some(app) = &self.android_app
                    && android_preview::open_device(app).is_err()
                {
                    self.terminal_status =
                        "Открой https://auth.openai.com/codex/device в браузере.".into()
                }
            }
        } else if !self.terminal_status.is_empty() {
            ui.colored_label(design::ORANGE, &self.terminal_status);
        }
        if !self.terminal_screen.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("pty")
                .max_height(if login { 360. } else { 255. })
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.terminal_screen)
                                .monospace()
                                .size(12.),
                        )
                        .wrap(),
                    );
                });
        }
        let mut stop = false;
        if let Some(session) = &self.terminal {
            if !matches!(self.cli_mode, "login" | "logout" | "status") {
                ui.add(
                    egui::TextEdit::singleline(&mut self.terminal_command)
                        .hint_text("Команда или сообщение")
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Отправить").clicked() {
                        match session.send_line(&self.terminal_command) {
                            Ok(()) => self.terminal_command.clear(),
                            Err(e) => self.terminal_status = e.to_string(),
                        }
                    }
                    for (label, key) in [
                        ("Enter", "\r"),
                        ("Вверх", "\x1b[A"),
                        ("Вниз", "\x1b[B"),
                        ("Esc", "\x1b"),
                        ("Ctrl+C", "\x03"),
                    ] {
                        if ui.button(label).clicked() {
                            let _ = session.send_bytes(key.as_bytes());
                        }
                    }
                });
            }
            if ui
                .button(if login {
                    "Отменить вход"
                } else {
                    "Закрыть терминал"
                })
                .clicked()
            {
                stop = true
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        } else if ui.button("Закрыть").clicked() {
            stop = true
        }
        if stop {
            self.terminal = None;
            self.terminal_screen.clear();
            self.cli_mode = "";
            self.terminal_status.clear();
            self.status.clear();
        }
    }
    pub(super) fn agent_controls(&mut self, ui: &mut egui::Ui) {
        if self.terminal.is_some() || !self.terminal_status.is_empty() {
            if matches!(self.cli_mode, "shell" | "debian" | "qwen") {
                if ui.button("Перейти в открытый терминал").clicked() {
                    self.tab = Tab::Linux
                }
            } else {
                self.console(ui);
                return;
            }
        }
        design::card().show(ui,|ui|{
        ui.set_min_width(ui.available_width());
        design::section(ui,"Codex · встроенный CLI");
        ui.small("Вход через ChatGPT по коду устройства. Debian и Node.js не нужны.");
        if design::action(ui,"Войти в Codex",true).clicked(){self.begin_local("login")}
        ui.horizontal_wrapped(|ui|{
            if ui.button("Проверить вход").clicked(){self.begin_local("status")}
            if ui.button("Выйти").clicked(){self.begin_local("logout")}
        });
        if design::action(ui,"Запустить Codex в проекте",false).clicked(){self.begin_local("codex")}
        ui.small("Сеанс хранится в данных APKForge. Терминал и локальные инструменты работают с теми же правами. Запускай только доверенный код.");
    });
        if !self.status.is_empty() {
            design::hint(ui, &self.status);
        }
        ui.separator();
        design::section(ui, "Qwen Code · Debian");
        if ui.button("Запустить Qwen Code CLI").clicked() {
            self.launch_local_agent_cli("qwen")
        }
        if ui.button("Настроить Linux").clicked() {
            self.tab = Tab::Linux
        }
    }
}
