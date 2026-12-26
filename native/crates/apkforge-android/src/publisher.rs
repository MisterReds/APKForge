use super::{android_preview, design, egui};
use apkforge_agent::github::{Client, Mode, Plan};
use jni::{
    JValue, JavaVM, jni_sig, jni_str,
    objects::{JObject, JString},
    refs::Global,
};
use std::{
    fs,
    path::Path,
    sync::mpsc::{self, Receiver},
};
use winit::platform::android::activity::AndroidApp;

// Only read the clipboard in response to an explicit user gesture.
// Never put the credential in egui text/undo state or on disk.
fn clipboard(app: &AndroidApp, copy: Option<&str>) -> Result<String, Box<dyn std::error::Error>> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw = app.activity_as_ptr() as jni::sys::jobject;
    vm.attach_current_thread(|env| -> Result<String, Box<dyn std::error::Error>> {
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let key = env.new_string("clipboard")?;
        let manager = env
            .call_method(
                &activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&key)],
            )?
            .l()?;
        if let Some(value)=copy{
            let label=env.new_string("GitHub")?;
            let text=env.new_string(value)?;
            let data=env.call_static_method(jni_str!("android/content/ClipData"),jni_str!("newPlainText"),jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),&[JValue::Object(&label),JValue::Object(&text)])?.l()?;
            env.call_method(&manager,jni_str!("setPrimaryClip"),jni_sig!("(Landroid/content/ClipData;)V"),&[JValue::Object(&data)])?;
            return Ok(String::new())
        }
        let clip = env
            .call_method(
                &manager,
                jni_str!("getPrimaryClip"),
                jni_sig!("()Landroid/content/ClipData;"),
                &[],
            )?
            .l()?;
        if clip.is_null() {
            return Err("empty".into());
        }
        let item = env
            .call_method(
                &clip,
                jni_str!("getItemAt"),
                jni_sig!("(I)Landroid/content/ClipData$Item;"),
                &[JValue::Int(0)],
            )?
            .l()?;
        let text = env
            .call_method(
                &item,
                jni_str!("getText"),
                jni_sig!("()Ljava/lang/CharSequence;"),
                &[],
            )?
            .l()?;
        if text.is_null() {
            return Err("no text".into());
        }
        let s = env
            .call_method(
                &text,
                jni_str!("toString"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        let s = unsafe { JString::from_raw(env, s.into_raw() as jni::sys::jstring) };
        Ok(s.try_to_string(env)?)
    })
}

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
    apk: Vec<u8>,
    ready: Option<(Client, Plan)>,
    job: Option<Receiver<Result<Reply, String>>>,
    error: String,
    link: String,
    repo: String,
    uploading: bool,
}
impl Publisher {
    pub fn leave(&mut self) {
        if !self.uploading {
            *self = Self::default()
        } else {
            self.open = false
        }
    }
    pub fn start(&mut self, root: &Path, id: &str, name: &str, path: &Path) {
        if self.uploading {
            self.open = true;
            return;
        }
        *self = Self {
            open: true,
            id: id.into(),
            project: name.into(),
            ..Default::default()
        };
        let count = fs::read_to_string(root.join("build-versions").join(id))
            .ok()
            .and_then(|s| s.parse::<u32>().ok());
        if let Some(n) = count {
            self.tag = format!("v1.0.{n}")
        }
        if let Ok(dest) = fs::read_to_string(root.join("github-targets").join(id)) {
            self.dest = dest
        }
        if fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() <= 80 * 1024 * 1024) {
            self.apk = fs::read(path).unwrap_or_default()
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
    pub fn render(&mut self, ui: &mut egui::Ui, app: &AndroidApp, root: &Path) {
        ui.heading("GitHub Releases");
        if let Some(rx) = &self.job {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Disconnected) => Err("Задача прервана".into()),
                Err(mpsc::TryRecvError::Empty) => {
                    ui.spinner();
                    ui.label(if self.uploading {
                        "Загружаю APK и публикую релиз…"
                    } else {
                        "Проверяю доступ к GitHub…"
                    });
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(300));
                    return;
                }
            };
            self.job = None;
            self.uploading = false;
            match result {
                Ok(Reply::Checked(client, plan)) => self.ready = Some((client, plan)),
                Ok(Reply::Published(repo, url)) => {
                    self.repo = repo;
                    self.link = url;
                    self.apk.clear();
                    let dir = root.join("github-targets");
                    if fs::create_dir_all(&dir)
                        .and_then(|_| fs::write(dir.join(&self.id), &self.repo))
                        .is_err()
                    {
                        self.error = "Не удалось запомнить адрес на устройстве.".into()
                    }
                }
                Err(e) => self.error = e,
            }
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
        if self.apk.is_empty() {
            ui.label("Нет доступного APK. Собери проект заново.");
            return;
        }
        ui.small(format!(
            "Только APK · {:.1} КБ · без отдельного архива исходников",
            self.apk.len() as f32 / 1024.
        ));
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
                } else {
                    ui.colored_label(design::ORANGE, "Публичный · APK будет доступен всем");
                }
                ui.label(format!("Тег · {}", p.tag()));
                ui.label(&self.notes);
            });
            ui.small("HTML, ресурсы и другие данные внутри APK смогут извлечь получатели. Проверь, что в них нет секретов.");
            if design::action(ui, "Подтвердить публикацию", true).clicked() {
                let (client, p) = self.ready.take().unwrap();
                let notes = self.notes.clone();
                let apk = self.apk.clone();
                self.uploading = true;
                self.run(ui, move || {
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
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.mode, Mode::Existing, "Существующий");
            ui.selectable_value(&mut self.mode, Mode::Private, "Новый закрытый");
            ui.selectable_value(&mut self.mode, Mode::Public, "Новый открытый");
        });
        let existing = self.mode == Mode::Existing;
        ui.label(if existing {
            "Владелец/репозиторий или URL"
        } else {
            "Имя в твоём аккаунте"
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.dest)
                .hint_text(if existing {
                    "username/my-app"
                } else {
                    "my-app"
                })
                .desired_width(f32::INFINITY)
                .char_limit(240),
        );
        if ui.button("Вставить адрес или имя").clicked() {
            match clipboard(app, None) {
                Ok(val)
                    if val.len() <= 240
                        && !val.contains("ghp_")
                        && !val.contains("github_pat_") =>
                {
                    self.dest = val.trim().into()
                }
                _ => self.error = "Скопируй адрес репозитория.".into(),
            }
        }
        ui.label("Тег релиза");
        ui.add(
            egui::TextEdit::singleline(&mut self.tag)
                .desired_width(f32::INFINITY)
                .char_limit(100),
        );
        ui.label("Что изменилось");
        ui.add(
            egui::TextEdit::multiline(&mut self.notes)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .char_limit(2500),
        );
        ui.add_space(4.);
        if !self.error.is_empty() {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.error);
        }
        ui.small("Скопируй токен GitHub (PAT). По кнопке ниже APKForge прочитает его из буфера обмена и проверит доступ. Токен не сохраняется на диске.");
        if design::action(ui, "Вставить токен и проверить", true).clicked() {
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
