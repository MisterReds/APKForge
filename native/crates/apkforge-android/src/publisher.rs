use super::clipboard::clipboard;
use super::{BuildRecord, ProjectStore, android_preview, design, egui};
use apkforge_agent::github::{self, Client, Mode, Plan};
use std::{
    fs,
    path::Path,
    sync::mpsc::{self, Receiver},
};
use winit::platform::android::activity::AndroidApp;

enum Reply {
    Checked(Client, Plan),
    Published(String, String),
}
#[derive(Default)]
pub struct Publisher {
    pub open: bool,
    id: String,
    project: String,
    mode: Mode,
    dest: String,
    tag: String,
    notes: String,
    build: Option<BuildRecord>,
    publication_finished: bool,
    ready: Option<(Client, Plan)>,
    job: Option<Receiver<Result<Reply, String>>>,
    error: String,
    link: String,
    repo: String,
    uploading: bool,
}
impl Publisher {
    pub fn leave(&mut self) {
        if !self.uploading && !self.publication_finished {
            *self = Self::default()
        } else {
            self.open = false
        }
    }
    pub fn start(&mut self, root: &Path, name: &str, build: BuildRecord) {
        if self.uploading {
            self.open = true;
            return;
        }
        let dest = load_target(root, &build.project).unwrap_or_default();
        *self = Self {
            open: true,
            project: name.into(),
            id: build.project.clone(),
            dest,
            tag: format!("v{}", build.version),
            build: Some(build),
            ..Default::default()
        };
    }

    pub fn shortcut(&mut self, ui: &mut egui::Ui) {
        if self.uploading || self.publication_finished {
            let title = if self.uploading {
                "Публикация на GitHub"
            } else if self.link.is_empty() {
                "Проверить выпуск"
            } else {
                "Последний релиз"
            };
            if ui.button(format!("{title} · {}", self.project)).clicked() {
                self.open = true;
            }
        }
    }

    fn run(&mut self, ui: &egui::Ui, f: impl FnOnce() -> Result<Reply, String> + Send + 'static) {
        let ctx = ui.ctx().clone();
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        self.error.clear();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }
    pub fn tick(&mut self, ctx: &egui::Context, root: &Path, status: &mut String, visible: bool) {
        let Some(rx) = &self.job else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Задача прервана. Проверь раздел Releases на GitHub.".into())
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(350));
                return;
            }
        };
        self.job = None;
        self.publication_finished = self.uploading;
        self.uploading = false;
        match result {
            Ok(Reply::Checked(client, plan)) => self.ready = Some((client, plan)),
            Ok(Reply::Published(repo, url)) => {
                self.repo = repo;
                self.link = url;
                if save_target(root, &self.id, &self.repo).is_err() {
                    self.error =
                        "Релиз опубликован. Не удалось запомнить адрес на устройстве.".into();
                }
            }
            Err(e) => self.error = e,
        }
        if self.publication_finished && !(visible && self.open) {
            *status = if self.link.is_empty() {
                format!("Проверь публикацию «{}» на вкладке «Сборка».", self.project)
            } else {
                format!("Релиз «{}» опубликован на GitHub.", self.project)
            };
        }
        ctx.request_repaint();
    }

    pub fn render(&mut self, ui: &mut egui::Ui, app: &AndroidApp, root: &Path) {
        ui.heading("GitHub Releases");
        if self.job.is_some() {
            ui.spinner();
            ui.label(if self.uploading {
                "Проверяю подпись APK, загружаю файл и сверяю SHA-256…"
            } else {
                "Проверяю доступ к GitHub…"
            });
            if self.uploading {
                design::hint(
                    ui,
                    "Можно перейти на другую вкладку. Не закрывай приложение до завершения публикации.",
                );
                if ui.button("Свернуть").clicked() {
                    self.leave();
                }
            } else if ui.button("Отменить проверку").clicked() {
                self.leave();
            }
            return;
        }
        if ui.button("‹ К сборке").clicked() {
            self.leave();
            return;
        }
        ui.add_space(6.);
        design::section(ui, &self.project);
        if !self.error.is_empty() && (!self.link.is_empty() || self.ready.is_some()) {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.error);
        }
        if !self.link.is_empty() {
            ui.colored_label(design::GREEN, "Релиз опубликован");
            ui.label(&self.link);
            if design::action(ui, "Скопировать адрес репозитория", false).clicked()
            {
                self.error.clear();
                if clipboard(app, Some(&format!("https://github.com/{}", self.repo))).is_err() {
                    self.error = "Не удалось скопировать адрес".into()
                }
            }
            if design::action(ui, "Открыть релиз", true).clicked()
                && android_preview::open_github(app, &self.link).is_err()
            {
                self.error = "Не удалось открыть браузер".into()
            }
            if design::action(ui, "Открыть репозиторий", false).clicked()
                && android_preview::open_github(app, &format!("https://github.com/{}", self.repo))
                    .is_err()
            {
                self.error = "Не удалось открыть браузер".into()
            }
            return;
        }
        let Some(build) = self.build.clone() else {
            ui.label("Выбери APK на вкладке сборки.");
            return;
        };
        ui.label(format!(
            "{} · версия {} ({})",
            build.package, build.version, build.code
        ));
        ui.small(format!(
            "Только подписанный APK · {} КБ",
            build.bytes.div_ceil(1024)
        ));
        if build.bytes > 80 * 1024 * 1024 {
            ui.label("Для публикации выбери APK до 80 МБ.");
            return;
        }
        ui.collapsing("Контрольная сумма SHA-256", |ui| {
            ui.monospace(&build.sha256);
        });
        if let Some((_, p)) = &self.ready {
            design::card().show(ui, |ui| {
                ui.label(format!("Аккаунт · {}", p.login()));
                ui.strong(p.repo());
                ui.label(if p.create() {
                    "Создать репозиторий"
                } else {
                    "Добавить новый релиз"
                });
                if p.private() {
                    ui.label("Приватный · только для участников");
                    design::hint(
                        ui,
                        "Для скачивания из закрытого репозитория потребуется авторизация.",
                    );
                } else {
                    ui.colored_label(design::ORANGE, "Публичный · APK будет доступен всем");
                    design::hint(ui, "После публикации адрес можно добавить в Obtainium.");
                }
                ui.label(format!("Тег · {}", p.tag()));
                ui.label(&self.notes);
            });
            ui.small("HTML, ресурсы и другие данные внутри APK смогут извлечь получатели. Проверь, что в них нет секретов.");
            if design::action(ui, "Подтвердить публикацию", true).clicked() {
                let (client, p) = self.ready.take().unwrap();
                let notes = self.notes.clone();
                let dir = root.to_path_buf();
                self.uploading = true;
                self.run(ui, move || {
                    let store = ProjectStore::open(dir).map_err(|e| e.to_string())?;
                    let apk = build
                        .verified_bytes(&store)
                        .map_err(|e| format!("Проверка APK не пройдена. {e}"))?;
                    let repo = p.repo().to_string();
                    client
                        .publish(p, &notes, &apk)
                        .map(|link| Reply::Published(repo, link))
                });
            } else if ui.button("Изменить").clicked() {
                self.ready = None
            }
            return;
        }
        ui.add_space(6.);
        let before = self.mode;
        design::section(ui, "Репозиторий");
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.mode, Mode::Existing, "Существующий");
            ui.selectable_value(&mut self.mode, Mode::Private, "Новый закрытый");
            ui.selectable_value(&mut self.mode, Mode::Public, "Новый открытый");
        });
        let existing = self.mode == Mode::Existing;
        if before != self.mode {
            self.error.clear();
            if existing {
                self.dest = load_target(root, &self.id).unwrap_or_default();
            } else if before == Mode::Existing {
                self.dest = build
                    .package
                    .rsplit('.')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
            }
        }
        ui.label(if existing {
            "Владелец/репозиторий или URL"
        } else {
            "Имя в твоём аккаунте"
        });
        super::system_input::line(
            ui,
            &mut self.dest,
            "Репозиторий GitHub",
            if existing {
                "username/my-app"
            } else {
                "my-app"
            },
            240,
        );
        if ui.button("Вставить адрес или имя").clicked() {
            match clipboard(app, None)
                .ok()
                .and_then(|text| github::destination(self.mode, &text).ok())
            {
                Some(value) => {
                    self.dest = value;
                    self.error.clear();
                }
                None => self.error = "Скопируй имя или HTTPS-адрес репозитория.".into(),
            }
        }
        ui.label("Тег релиза");
        super::system_input::line(ui, &mut self.tag, "Тег релиза", "v1.0.2", 100);
        ui.label("Что изменилось");
        let notes = ui.add(
            egui::TextEdit::multiline(&mut self.notes)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .char_limit(2500),
        );
        super::system_input::edit(
            ui,
            notes,
            &mut self.notes,
            "Описание релиза",
            super::system_input::Kind::Multiline,
            2500,
        );
        ui.add_space(4.);
        if !self.error.is_empty() {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.error);
        }
        ui.small("Скопируй токен GitHub (PAT). По кнопке ниже APKForge прочитает его из буфера обмена и проверит доступ. Токен не сохраняется на диске.");
        if design::action(ui, "Вставить токен и проверить", true).clicked() {
            if let Err(e) = github::destination(self.mode, &self.dest) {
                self.error = e;
                return;
            }
            if github::looks_secret(&self.notes) || github::looks_secret(&self.tag) {
                self.error = "Токен нельзя указывать в теге и описании релиза.".into();
                return;
            }
            self.publication_finished = false;
            let result = clipboard(app, None)
                .map_err(|_| "Нет текста в буфере обмена.".to_owned())
                .and_then(|s| {
                    if !s.trim().starts_with("github_pat_") && !s.trim().starts_with("ghp_") {
                        return Err("Скопируй персональный токен GitHub.".to_owned());
                    }
                    Client::new(s)
                });
            match result {
                Ok(c) => {
                    let (mode, dest, tag) = (self.mode, self.dest.clone(), self.tag.clone());
                    self.run(ui, move || {
                        c.check(mode, &dest, &tag)
                            .map(|plan| Reply::Checked(c, plan))
                    });
                }
                Err(e) => self.error = e,
            }
        }
        ui.small("Для обновлений нужен Contents → Write. Для создания также нужен Repository creation → Write или Administration → Write и доступ к новому репозиторию. Можно использовать отдельный краткосрочный токен.");
        if ui.button("Создать токен на GitHub").clicked()
            && android_preview::open_github(
                app,
                "https://github.com/settings/personal-access-tokens/new",
            )
            .is_err()
        {
            self.error = "Открой GitHub → Settings → Developer settings".into()
        }
    }
}

fn load_target(root: &Path, id: &str) -> Option<String> {
    let dir = root.join("github-targets");
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let path = dir.join(id);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 210) {
        return None;
    }
    github::destination(Mode::Existing, &fs::read_to_string(path).ok()?).ok()
}

fn save_target(root: &Path, id: &str, repo: &str) -> std::io::Result<()> {
    use std::io::Write;
    let dir = root.join("github-targets");
    fs::create_dir_all(&dir)?;
    if !fs::symlink_metadata(&dir)?.is_dir() {
        return Err(std::io::Error::other("Неверная папка GitHub."));
    }
    let temp = dir.join(format!(
        ".tmp-{id}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut file = fs::File::create_new(&temp)?;
    let result = file
        .write_all(repo.as_bytes())
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, dir.join(id)));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
