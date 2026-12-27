//! Account controls stay native. OAuth credentials belong to the official CLI.
use super::{ForgeApp, Tab, android_preview, clipboard, design, egui};
use apkforge_runtime::account::{Action, Event, Pending};
use std::{
    fs,
    io::Write,
    process::Command,
    time::{Duration, Instant},
};
use winit::platform::android::activity::AndroidApp;

#[derive(Default)]
pub(super) struct Login {
    pending: Option<Pending>,
    started: Option<Instant>,
    mode: Option<Action>,
    challenge: Option<Event>,
    pub(super) connected: Option<bool>,
    message: String,
    failed: bool,
    logout: bool,
    opened: bool,
}

impl Login {
    pub(super) fn running(&self) -> bool {
        self.pending.is_some()
    }
    fn clear(&mut self) {
        self.pending = None;
        self.started = None;
        self.challenge = None;
        self.mode = None;
        self.opened = false;
        self.logout = false;
    }
    fn launch(&mut self, app: &AndroidApp) {
        let launched = match &self.challenge {
            Some(Event::Browser(url)) => android_preview::open_authorize(app, url),
            Some(Event::Device(_)) => android_preview::open_device(app),
            _ => return,
        };
        self.opened = true;
        if launched.is_err() {
            self.failed = true;
            self.message =
                "Не удалось открыть ссылку. Включи браузер Android и повтори попытку.".into();
        } else {
            self.failed = false;
            self.message =
                "Заверши вход в браузере и вернись сюда. Оставь APKForge открытым.".into();
        }
    }
    pub(super) fn tick(&mut self, app: Option<&AndroidApp>, ctx: &egui::Context, visible: bool) {
        let Some(session) = &self.pending else {
            return;
        };
        if let Some(update) = session.poll() {
            match update {
                Event::Account(connected) => {
                    self.connected = Some(connected);
                    self.failed = false;
                    self.message = match (self.mode, connected) {
                        (Some(Action::Logout), false) => "Сеанс завершён.",
                        (Some(Action::Logout), true) => "Сеанс остался активным. Проверь вход.",
                        (_, true) => "Вход выполнен. Теперь можно работать с проектом.",
                        (_, false) => "Активного сеанса нет. Войди через ChatGPT.",
                    }
                    .into();
                    self.clear();
                }
                Event::Failed(msg) => {
                    self.failed = true;
                    self.message = msg;
                    self.clear();
                }
                other => {
                    self.message.clear();
                    self.challenge = Some(other);
                }
            }
        }
        if !self.opened
            && matches!(self.challenge, Some(Event::Browser(_)))
            && visible
            && ctx.input(|i| i.focused)
            && let Some(app) = app
        {
            self.launch(app);
        }
        ctx.request_repaint_after(Duration::from_millis(220));
    }
}

impl ForgeApp {
    pub(super) fn codex_command(&self) -> Result<Command, String> {
        self.android_command(true)
    }
    pub(super) fn android_command(&self, codex: bool) -> Result<Command, String> {
        let files = self.private_files_path();
        let home = files.join("local-cli");
        let tmp = files.join("local-tmp");
        let state = home.join(".codex");
        for dir in [&home, &tmp, &state] {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
                return Err("Неверная папка Codex.".into());
            }
        }
        let app = self.android_app.as_ref().ok_or("Android недоступен")?;
        let native = super::android_proot::native_libraries(app).map_err(|e| e.to_string())?;
        let exe = if codex {
            native.join("libcodex.so")
        } else {
            "/system/bin/sh".into()
        };
        if !exe.is_file() {
            return Err("Эта сборка APKForge не содержит Codex для Android.".into());
        }
        let cert = home.join("ca-bundle.crt");
        let temp = tmp.join(format!(
            "ca-{}.tmp",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut file = fs::File::create_new(&temp).map_err(|e| e.to_string())?;
        if let Err(e) = file
            .write_all(include_bytes!("codex-ca.crt"))
            .and_then(|_| fs::rename(&temp, &cert))
        {
            let _ = fs::remove_file(temp);
            return Err(format!("Не удалось подготовить сертификаты для Codex. {e}"));
        }
        let mut c = Command::new(exe);
        c.current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("TMPDIR", tmp)
            .env("PATH", "/system/bin:/system/xbin")
            .env("SHELL", "/system/bin/sh")
            .env("ANDROID_ROOT", "/system")
            .env("ANDROID_DATA", "/data")
            .env("LANG", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .env("SSL_CERT_FILE", &cert)
            .env("CODEX_CA_CERTIFICATE", &cert)
            .env("CODEX_HOME", state);
        Ok(c)
    }
    pub(super) fn start_sign_in(&mut self, action: Action) {
        if self.login.running() {
            return;
        }
        self.login.clear();
        self.login.failed = false;
        self.status.clear();
        match self.codex_command() {
            Ok(command) => {
                self.login.mode = Some(action);
                self.login.started = Some(Instant::now());
                self.login.pending =
                    Some(Pending::start(command, action, env!("CARGO_PKG_VERSION")));
                self.login.message = match action {
                    Action::Browser => "Запрашиваю ссылку для входа…",
                    Action::Device => "Получаю код устройства от OpenAI…",
                    Action::Check => "Проверяю сеанс Codex…",
                    Action::Logout => "Завершаю сеанс…",
                }
                .into();
            }
            Err(e) => {
                self.login.message = e;
                self.login.failed = true;
            }
        }
    }
    fn region_help(&mut self, ui: &mut egui::Ui) {
        design::hint(
            ui,
            "Если OpenAI показывает ошибку unsupported_country_region_territory, проверь доступность сервиса в своём регионе.",
        );
        if ui.button("Список стран на сайте OpenAI").clicked()
            && let Some(app) = &self.android_app
            && android_preview::open_supported_regions(app).is_err()
        {
            self.login.failed = true;
            self.login.message = "Не удалось открыть справку. Проверь браузер Android.".into();
        }
    }

    pub(super) fn login_controls(&mut self, ui: &mut egui::Ui) {
        design::card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                design::section(ui,"Codex");
                if let Some(when) = self.login.started {
                    ui.spinner();
                    let elapsed = when.elapsed().as_secs();
                    ui.monospace(format!("{}:{:02}", elapsed / 60, elapsed % 60));
                }
                else if self.login.connected==Some(true){ui.colored_label(design::GREEN,"Подключён");}
            });
            if !self.login.message.is_empty(){
                ui.colored_label(if self.login.failed {egui::Color32::LIGHT_RED}else{design::MUTED},&self.login.message);
            }
            if self.login.running(){
                if let Some(Event::Device(value))=&self.login.challenge{
                    design::hint(ui,"Введи этот код только на странице входа OpenAI. Никому его не отправляй.");
                    ui.horizontal_wrapped(|ui|{
                        ui.label(egui::RichText::new(value.as_str()).size(23.).monospace().color(design::ORANGE));
                        if ui.button("Копировать код").clicked() && let Some(app)=&self.android_app{
                            self.login.message=if clipboard::copy_sensitive(app,value).is_ok(){"Код скопирован. Вставь его на странице OpenAI."}else{"Введи код вручную на странице OpenAI."}.into();
                        }
                    });
                }
                if self.login.challenge.is_some() && design::action(ui,"Открыть страницу входа",true).clicked()
                    && let Some(app)=&self.android_app { self.login.launch(app); }
                if ui.button(if matches!(self.login.mode,Some(Action::Browser|Action::Device)){"Отменить вход"}else{"Закрыть"}).clicked(){
                    self.login.clear();
                    self.login.message="Запрос остановлен. Состояние можно проверить повторно.".into();
                }
                if self.login.challenge.is_some() {
                    design::hint(ui, "Если браузер показал ошибку, отмени вход. APKForge не видит содержимое страницы.");
                    ui.collapsing("Помощь со входом", |ui| self.region_help(ui));
                }
                return;
            }
            if self.login.logout {
                ui.label("Завершить сеанс Codex на этом устройстве?");
                ui.horizontal_wrapped(|ui|{
                    if ui.button("Да, выйти").clicked(){self.start_sign_in(Action::Logout);}
                    if ui.button("Отмена").clicked(){self.login.logout=false;}
                });
                return;
            }
            if self.login.connected!=Some(true) {
                design::hint(ui,"Вход через ChatGPT откроется в браузере на этом телефоне.");
                if design::action(ui,"Войти в Codex",true).clicked(){self.start_sign_in(Action::Browser);}
                ui.horizontal_wrapped(|ui|{
                    if ui.button("По коду устройства").clicked(){self.start_sign_in(Action::Device);}
                    if ui.button("Проверить вход").clicked(){self.start_sign_in(Action::Check);}
                });
                ui.collapsing("Помощь со входом",|ui|{
                    design::hint(ui,"При входе по коду устройства разреши этот способ в настройках безопасности ChatGPT, если он доступен. Если браузер не вернулся в приложение автоматически, открой APKForge и проверь вход.");
                    self.region_help(ui);
                    if ui.button("Войти через терминал Codex").clicked(){self.begin_local("login");}
                });
            }else{
                ui.horizontal_wrapped(|ui|{
                    if ui.button("Проверить вход").clicked(){self.start_sign_in(Action::Check);}
                    if ui.button("Выйти").clicked(){self.login.logout=true;}
                });
            }
        });
    }
    pub(super) fn login_tick(&mut self, ctx: &egui::Context) {
        self.login
            .tick(self.android_app.as_ref(), ctx, self.tab == Tab::Agents);
    }
}
