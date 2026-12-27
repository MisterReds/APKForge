use super::{ForgeApp, Tab, android_preview, design, egui};
use apkforge_runtime::{TerminalEvent, TerminalSession};
use std::{fs, process::Command};

fn running_label(mode: &str) -> &'static str {
    match mode {
        "login" => "Запрашиваю код входа у OpenAI…",
        "shell" => "Терминал Android",
        "node" => "Node.js · JavaScript",
        "js" => "QuickJS · JavaScript",
        "codex" => "Codex CLI",
        "qwen" | "qwen-native" => "Qwen Code",
        "logout" => "Выход из Codex…",
        "status" => "Проверяю вход…",
        _ => "Терминал",
    }
}

fn terminal_color(color: apkforge_runtime::TerminalColor, default: egui::Color32) -> egui::Color32 {
    use apkforge_runtime::TerminalColor::*;
    use egui::Color32 as C;
    match color {
        Default => default,
        Rgb(r, g, b) => C::from_rgb(r, g, b),
        Idx(i @ 0..=15) => {
            let normal = [
                C::from_gray(23),
                C::LIGHT_RED,
                design::GREEN,
                C::LIGHT_YELLOW,
                C::from_rgb(127, 171, 255),
                design::LILAC,
                C::from_rgb(137, 218, 239),
                C::from_gray(234),
            ];
            if i == 8 {
                design::MUTED
            } else {
                normal[(i % 8) as usize]
            }
        }
        Idx(i @ 232..=255) => C::from_gray((i - 232) * 10 + 8),
        Idx(i) => {
            let n = i - 16;
            let value = |k| if k == 0 { 0 } else { 55 + 40 * k };
            C::from_rgb(value(n / 36), value((n % 36) / 6), value(n % 6))
        }
    }
}
fn display_terminal(ui: &mut egui::Ui, screen: &apkforge_runtime::TerminalScreen, login: bool) {
    let w = ui.available_width();
    let mut job = egui::text::LayoutJob::default();
    let size = ui.fonts_mut(|fonts| {
        let mut size = 13.;
        while size > 9.
            && fonts.glyph_width(&egui::FontId::monospace(size), 'M')
                * (apkforge_runtime::TERMINAL_COLS as f32)
                > w - 4.
        {
            size -= 0.25;
        }
        size
    });
    for span in &screen.spans {
        let mut color = terminal_color(span.fg, design::TEXT);
        let mut background = terminal_color(span.bg, design::BG);
        if span.inverse {
            std::mem::swap(&mut color, &mut background);
        }
        job.append(
            &span.text,
            0.,
            egui::TextFormat {
                font_id: egui::FontId::monospace(size),
                color,
                background,
                ..Default::default()
            },
        );
    }
    egui::ScrollArea::both()
        .id_salt("pty")
        .max_height(if login {
            360.
        } else {
            (ui.ctx().content_rect().height() * 0.54).clamp(128., 418.)
        })
        .auto_shrink([false, true])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            ui.add(egui::Label::new(job).extend().selectable(false));
        });
}
pub(super) fn qwen_command(
    app: &winit::platform::android::activity::AndroidApp,
    home: &std::path::Path,
) -> Result<Command, String> {
    fs::create_dir_all(home).map_err(|e| e.to_string())?;
    if !fs::symlink_metadata(home).is_ok_and(|m| m.is_dir()) {
        return Err("Неверная папка Qwen.".into());
    }
    let tools = super::local_tools::bundled(app)?;
    if !tools.qwen_ready() {
        let asset = app
            .asset_manager()
            .open(c"qwen-code.tar.gz")
            .ok_or("В APK нет Qwen Code.")?;
        tools
            .install_qwen(asset)
            .map_err(|e| format!("Подготовка Qwen. {e}"))?;
    }
    let mut command = tools.qwen().map_err(|e| e.to_string())?;
    command.env("HOME", home);
    Ok(command)
}

impl ForgeApp {
    pub(super) fn start_qwen(&mut self, ctx: &egui::Context) -> Result<(), String> {
        let app = self.android_app.clone().ok_or("Нет Android Activity")?;
        let tools = super::local_tools::bundled(&app)?;
        let home = self.private_files_path().join("local-qwen");
        let mut cwd = home.clone();
        if let Some(p) = self.project.as_ref().filter(|p| !p.legacy) {
            if self.dirty {
                return Err("Сначала сохрани изменения в редакторе.".into());
            }
            let store = self.store.as_ref().ok_or("Хранилище недоступно")?;
            store
                .checkpoint(&p.id, "Перед запуском Qwen Code")
                .map_err(|e| format!("Не удалось создать снимок. {e}"))?;
            cwd = store.workspace_root().join("projects").join(&p.id);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.tools.qwen_start = Some(rx);
        self.cli_mode = "qwen-native";
        self.terminal_status = if tools.qwen_ready() {
            "Подготавливаю сеанс Qwen Code…"
        } else {
            "Распаковываю Qwen Code из APK. Это нужно только при первом запуске."
        }
        .into();
        self.terminal_screen.clear();
        self.terminal_command.clear();
        self.status.clear();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<Command, String> {
                let mut command = qwen_command(&app, &home)?;
                command.current_dir(cwd);
                Ok(command)
            })();
            let _ = tx.send(result);
            context.request_repaint();
        });
        Ok(())
    }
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
                    .checkpoint(&p.id, "Перед запуском терминала")
                    .map_err(|e| format!("Ошибка снимка: {e}"))?;
                cwd = store.workspace_root().join("projects").join(&p.id);
            } else if mode == "codex" {
                return Err(
                    "Выбери проект на вкладке «Проекты». Для входа проект не нужен.".into(),
                );
            }
        }
        let mut command = if mode == "node" {
            super::local_tools::bundled(self.android_app.as_ref().ok_or("Нет Android Activity")?)?
                .node_shell()
                .map_err(|e| e.to_string())?
        } else if mode == "js" {
            super::local_tools::bundled(self.android_app.as_ref().ok_or("Нет Android Activity")?)?
                .js_shell()
                .map_err(|e| e.to_string())?
        } else if mode == "shell" {
            let mut c = self.android_command(false)?;
            c.arg("-i");
            c
        } else {
            let mut c = self.codex_command()?;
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
        let mut path = "/system/bin:/system/xbin".to_owned();
        if matches!(mode, "codex" | "node" | "shell") {
            let tools = super::local_tools::bundled(
                self.android_app.as_ref().ok_or("Android недоступен.")?,
            )?;
            let bin = tools.bin_dir().map_err(|e| e.to_string())?;
            path.push(':');
            path.push_str(&bin.to_string_lossy());
            if mode == "shell" {
                tools
                    .init_shell(&mut command, &files)
                    .map_err(|e| e.to_string())?;
            }
        }
        command
            .current_dir(cwd)
            .env("HOME", home)
            .env("SHELL", "/system/bin/sh")
            .env("PATH", path)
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
                self.terminal_status = running_label(mode).into();
            }
            Err(e) => {
                self.terminal_status = e;
                self.cli_mode = "";
            }
        }
    }
    pub(super) fn console(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.tools.qwen_start {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("Прервана подготовка Qwen Code.".into())
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.spinner();
                    ui.label(&self.terminal_status);
                    if ui.button("Отменить запуск").clicked() {
                        self.tools.qwen_start = None;
                        self.terminal_status.clear();
                        self.cli_mode = "";
                    }
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(180));
                    return;
                }
            };
            self.tools.qwen_start = None;
            match result.and_then(|cmd| TerminalSession::start(cmd).map_err(|e| e.to_string())) {
                Ok(session) => {
                    self.preview = None;
                    self.terminal = Some(session);
                    self.terminal_status = "Qwen Code · Node.js".into();
                }
                Err(e) => self.terminal_status = format!("Не удалось запустить Qwen Code. {e}"),
            }
        }
        let mut finished = false;
        if let Some(session) = &self.terminal {
            for _ in 0..8 {
                match session.try_event() {
                    Some(TerminalEvent::Screen(s)) => self.terminal_screen = s,
                    Some(TerminalEvent::Error(e)) => self.terminal_status = e,
                    Some(TerminalEvent::Exited(code)) => {
                        if self.cli_mode == "login" && code == Some(0) {
                            self.login = Default::default();
                        }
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
                .text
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
        if !self.terminal_screen.text.trim().is_empty() {
            display_terminal(ui, &self.terminal_screen, login);
        } else if self.terminal.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Запускаю процесс…");
            });
        }
        let mut stop = false;
        if let Some(session) = &self.terminal {
            if !matches!(self.cli_mode, "login" | "logout" | "status") {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.terminal_command)
                        .password(self.tools.secret)
                        .char_limit(4096)
                        .hint_text("Команда или сообщение")
                        .desired_width(f32::INFINITY),
                );
                let field = super::system_input::edit(
                    ui,
                    field,
                    &mut self.terminal_command,
                    "Команда или сообщение",
                    if self.tools.secret {
                        super::system_input::Kind::Password
                    } else {
                        super::system_input::Kind::Line
                    },
                    4096,
                );
                ui.horizontal_wrapped(|ui| {
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Отправить").clicked() || enter {
                        if enter {
                            field.request_focus();
                        }
                        match session.send_line(&self.terminal_command) {
                            Ok(()) => {
                                zeroize::Zeroize::zeroize(&mut self.terminal_command);
                                self.tools.secret = false;
                                self.terminal_status = running_label(self.cli_mode).into();
                            }
                            Err(e) => self.terminal_status = e.to_string(),
                        }
                    }
                    if ui.button("Вставить").clicked() {
                        match self
                            .android_app
                            .as_ref()
                            .and_then(|a| super::clipboard::clipboard(a, None).ok())
                        {
                            Some(text)
                                if text.trim_end().len() + self.terminal_command.len() <= 4096
                                    && !text.trim_end().chars().any(char::is_control) =>
                            {
                                self.terminal_command.push_str(text.trim_end());
                            }
                            _ => {
                                self.terminal_status =
                                    "Вставь одну строку текста до 4096 байт.".into()
                            }
                        }
                    }
                    ui.toggle_value(&mut self.tools.secret, "Скрыть ввод");
                    for (label, key) in [
                        ("Enter", "\r"),
                        ("Вверх", "\x1b[A"),
                        ("Вниз", "\x1b[B"),
                        ("Влево", "\x1b[D"),
                        ("Вправо", "\x1b[C"),
                        ("Tab", "\t"),
                        ("Esc", "\x1b"),
                        ("Стереть", "\x7f"),
                        ("Ctrl+D", "\x04"),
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
            self.tools.secret = false;
            zeroize::Zeroize::zeroize(&mut self.terminal_command);
            self.terminal_screen.clear();
            self.cli_mode = "";
            self.terminal_status.clear();
            self.status.clear();
        }
    }
    pub(super) fn agent_controls(&mut self, ui: &mut egui::Ui) {
        if self.terminal.is_some() || !self.terminal_status.is_empty() {
            if matches!(self.cli_mode, "shell" | "debian" | "qwen" | "js" | "node") {
                if ui.button("Перейти в открытый терминал").clicked() {
                    self.tab = Tab::Linux
                }
            } else {
                self.console(ui);
                return;
            }
        }
        if self.terminal.is_some() || !self.terminal_status.is_empty() {
            return;
        }
        self.login_controls(ui);
        if self.login.running() {
            return;
        }
        if self.project.is_some() {
            if design::action(ui, "Терминал Codex в проекте", false).clicked() {
                self.begin_local("codex");
            }
            design::hint(
                ui,
                "Терминал может менять файлы APKForge. Перед запуском сохраняется снимок проекта.",
            );
        } else if ui.button("Выбрать проект").clicked() {
            self.tab = Tab::Projects;
        }
        if !self.status.is_empty() {
            design::hint(ui, &self.status);
        }
        design::card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            design::section(ui,"Qwen Code");
            design::hint(ui,"Node.js и Qwen Code уже в APK. Для запросов выбери провайдера и войди в терминале.");
            if let Some(p)=self.project.as_ref().filter(|p|!p.legacy){
                ui.label(format!("Папка проекта — {}",p.name));
            }
            if design::action(ui,"Запустить Qwen Code",false).clicked()
                && let Err(e)=self.start_qwen(ui.ctx()){self.status=e;}
            design::hint(ui,"Стрелками выбери пункт, затем нажми Enter. Терминал имеет доступ к файлам APKForge.");
            ui.collapsing("Дополнительно",|ui|{
                if ui.button("Qwen Code в Debian").clicked(){self.launch_local_agent_cli("qwen")}
                if ui.button("Настроить Linux").clicked(){self.tab=Tab::Linux}
            });
        });
    }
}
