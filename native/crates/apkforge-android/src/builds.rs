use super::{BuildRecord, ForgeApp, ProjectInfo, ProjectStore, design, egui, history, releases};
use apkforge_packager::BuildSettings;
use std::sync::mpsc::{self, Receiver};

struct Loaded {
    config: BuildSettings,
    records: Vec<BuildRecord>,
    counter: u32,
    hash: String,
    hidden: usize,
    icons: Vec<String>,
}
impl Loaded {
    fn read(store: &ProjectStore, id: &str) -> releases::Result<Self> {
        let config = releases::settings(store, id)?;
        let records = releases::history(store, id)?;
        let counter = releases::last_version(store, id)?;
        let files = store.project_files(id)?;
        let hidden = files
            .iter()
            .filter(|f| apkforge_core::private_path(&f.path))
            .count();
        let icons = files
            .into_iter()
            .filter(|f| {
                f.path.to_ascii_lowercase().ends_with(".png")
                    && !apkforge_core::private_path(&f.path)
            })
            .map(|f| f.path)
            .collect();
        Ok(Self {
            config,
            records,
            counter,
            hash: store.source_hash(id)?,
            hidden,
            icons,
        })
    }
}

#[derive(Default)]
pub(super) struct Shelf {
    loading: Option<Receiver<Result<Loaded, String>>>,
    pub(super) selected: Option<BuildRecord>,
    settings: BuildSettings,
    loaded: Option<Loaded>,
    error: String,
    delete: Option<BuildRecord>,
    #[cfg(target_os = "android")]
    export: Option<Receiver<Result<String, String>>>,
}
impl Shelf {
    pub(super) fn invalidate(&mut self) {
        self.selected = None;
        self.loading = None;
        self.loaded = None;
        self.delete = None;
        self.error.clear();
    }
    fn load(&mut self, ui: &mut egui::Ui, store: &ProjectStore, project: &ProjectInfo) -> bool {
        if self.loaded.is_some() {
            return true;
        }
        if !self.error.is_empty() {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.error);
            if ui.button("Прочитать заново").clicked() {
                self.error.clear();
            }
            return false;
        }
        if self.loading.is_none() {
            let store = store.clone();
            let id = project.id.clone();
            let ctx = ui.ctx().clone();
            let (sender, rx) = mpsc::channel();
            self.loading = Some(rx);
            std::thread::spawn(move || {
                let result = Loaded::read(&store, &id).map_err(|e| e.to_string());
                let _ = sender.send(result);
                ctx.request_repaint();
            });
        }
        match self.loading.as_ref().unwrap().try_recv() {
            Ok(Ok(items)) => {
                if self.selected.is_none()
                    && let Some(record) = items
                        .records
                        .first()
                        .filter(|r| r.sources.as_deref() == Some(&items.hash))
                {
                    self.selected = Some(record.clone());
                }
                self.settings = items.config.clone();
                self.loaded = Some(items);
                self.loading = None;
                true
            }
            Ok(Err(e)) => {
                self.loading = None;
                self.error = format!("Не удалось загрузить сборки. {e}");
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.loading = None;
                self.error = "Загрузка прервана.".into();
                false
            }
            Err(mpsc::TryRecvError::Empty) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Читаю историю сборок…");
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(200));
                false
            }
        }
    }
}
impl ForgeApp {
    pub(super) fn prepare_shelf(&mut self, ui: &mut egui::Ui, p: &ProjectInfo) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        if !self.shelf.load(ui, store, p) {
            return false;
        }
        let data = self.shelf.loaded.as_mut().unwrap();
        let config = &mut self.shelf.settings;
        let next = data.counter.max(1) + 1;
        if data.hidden > 0 {
            ui.colored_label(
                design::ORANGE,
                format!("Личные файлы исключены из APK и ZIP · {}", data.hidden),
            );
        }
        egui::CollapsingHeader::new("Настройки APK")
            .id_salt(("apk-settings", &p.id))
            .show(ui, |ui| {
                ui.label("Название на телефоне");
                ui.add(
                    egui::TextEdit::singleline(&mut config.label)
                        .desired_width(f32::INFINITY)
                        .hint_text(&p.name)
                        .char_limit(80),
                );
                ui.label("Пакет приложения");
                ui.add_enabled(
                    data.counter == 0,
                    egui::TextEdit::singleline(&mut config.package)
                        .desired_width(f32::INFINITY)
                        .char_limit(150),
                );
                design::hint(
                    ui,
                    if data.counter == 0 {
                        "После первой сборки пакет закрепится за проектом."
                    } else {
                        "Этот пакет и подпись сохраняются при обновлениях."
                    },
                );
                ui.label(format!("Версия · код {next}"));
                ui.add(
                    egui::TextEdit::singleline(&mut config.version)
                        .desired_width(f32::INFINITY)
                        .hint_text(format!("Автоматически · 1.0.{next}"))
                        .char_limit(48),
                );
                ui.checkbox(&mut config.internet, "Разрешить интернет");
                ui.label("Иконка приложения");
                if data.icons.is_empty() {
                    design::hint(ui, "Добавь в проект квадратный PNG до 1024 × 1024.");
                }
                ui.selectable_value(&mut config.icon, String::new(), "Стандартная иконка");
                for icon in &data.icons {
                    ui.selectable_value(&mut config.icon, icon.clone(), icon);
                }
            });
        if *config != data.config {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Сохранить настройки").clicked() {
                    match releases::save_settings(store, &p.id, config) {
                        Ok(()) => {
                            data.config = config.clone();
                            self.shelf.selected = None;
                            self.status = "Настройки сохранены. Собери новую версию.".into();
                        }
                        Err(e) => self.status = format!("Проверь настройки. {e}"),
                    }
                }
                if ui.button("Отменить").clicked() {
                    *config = data.config.clone();
                }
            });
            return false;
        }
        true
    }

    #[cfg(target_os = "android")]
    fn export_build(&mut self, ctx: &egui::Context, record: &BuildRecord, install: bool) {
        let (Some(app), Some(store)) = (self.android_app.clone(), self.store.clone()) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.shelf.export = Some(rx);
        let record = record.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> releases::Result<String> {
                let path = record.verified_path(&store)?;
                let short = record
                    .package
                    .rsplit('.')
                    .next()
                    .unwrap_or("app")
                    .chars()
                    .take(55)
                    .collect::<String>();
                let filename = format!("{short}-{}.apk", record.code);
                super::android_share::export_signed_apk(&app, &path, &filename, install)?;
                Ok(if install {
                    "Отправлено в установщик Android. Подтверди установку.".into()
                } else {
                    format!("Сохранено в Download/APKForge · {filename}")
                })
            })()
            .map_err(|e| e.to_string());
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    pub(super) fn render_shelf(&mut self, ui: &mut egui::Ui, project: &ProjectInfo) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let Some(data) = &self.shelf.loaded else {
            return;
        };
        let records = data.records.clone();
        let hash = data.hash.clone();
        #[cfg(target_os = "android")]
        if let Some(rx) = &self.shelf.export {
            match rx.try_recv() {
                Ok(Ok(text)) => self.status = text,
                Ok(Err(e)) => self.status = format!("Не удалось передать APK. {e}"),
                Err(mpsc::TryRecvError::Disconnected) => self.status = "Экспорт прерван".into(),
                Err(mpsc::TryRecvError::Empty) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Проверяю подпись и копирую APK…");
                    });
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(220));
                    return;
                }
            }
            self.shelf.export = None;
        }
        if let Some(current) = self.shelf.selected.clone() {
            design::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.colored_label(
                    design::GREEN,
                    format!("APK {} · сборка {}", current.version, current.code),
                );
                ui.small(format!(
                    "{} КБ  ·  {}",
                    current.bytes.div_ceil(1024),
                    history::date(current.timestamp)
                ));
                ui.small(&current.package);
                if current.sources.as_deref() != Some(&hash) {
                    ui.colored_label(
                        design::ORANGE,
                        if current.sources.is_none() {
                            "Сборка из предыдущей версии APKForge."
                        } else {
                            "В проекте есть более свежие правки."
                        },
                    );
                }
                #[cfg(target_os = "android")]
                ui.horizontal_wrapped(|ui| {
                    if ui.button("В загрузки").clicked() {
                        self.export_build(ui.ctx(), &current, false);
                    }
                    if ui.button("Установить APK").clicked() {
                        self.export_build(ui.ctx(), &current, true);
                    }
                });
                #[cfg(all(target_os = "android", feature = "qwen-agent"))]
                if design::action(ui, "Опубликовать на GitHub", false).clicked() {
                    match current.verified_path(&store) {
                        Ok(path) => self.publisher.start(
                            &self.private_root,
                            &project.id,
                            &project.name,
                            &path,
                            &current.version,
                        ),
                        Err(e) => self.status = format!("Проверка APK не пройдена. {e}"),
                    }
                }
                ui.collapsing("Подпись и контрольная сумма", |ui| {
                    ui.small("SHA-256 файла");
                    ui.small(&current.sha256);
                    ui.small("SHA-256 сертификата");
                    ui.small(&current.certificate);
                });
            });
        }
        if records.is_empty() {
            return;
        }
        ui.collapsing(format!("Архив APK · {}", records.len()), |ui| {
            for item in &records {
                ui.push_id(item.code, |ui| {
                    ui.small(format!(
                        "{} · {} КБ",
                        history::date(item.timestamp),
                        item.bytes.div_ceil(1024)
                    ));
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(
                                self.shelf.selected.as_ref() == Some(item),
                                format!("{} · № {}", item.version, item.code),
                            )
                            .clicked()
                        {
                            self.shelf.selected = Some(item.clone());
                            self.status = format!("Выбрана сборка № {}", item.code);
                        }
                        if ui.button("Удалить").clicked() {
                            self.shelf.delete = Some(item.clone());
                        }
                    });
                    if self.shelf.delete.as_ref() == Some(item) {
                        ui.label("Удалить APK из архива? Проект и ключ останутся.");
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Отмена").clicked() {
                                self.shelf.delete = None;
                            }
                            if ui.button("Удалить APK").clicked() {
                                match item.delete(&store) {
                                    Ok(()) => {
                                        self.shelf.invalidate();
                                        self.status = "APK удалён из архива.".into();
                                    }
                                    Err(e) => self.status = format!("Не удалось удалить APK. {e}"),
                                }
                            }
                        });
                    }
                });
            }
        });
    }
}
