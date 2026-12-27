use super::{ForgeApp, ProjectInfo, android_share, design, egui};
use apkforge_packager::backup;
use std::{
    fs,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone)]
enum Mode {
    Export(ProjectInfo),
    Restore(Arc<[u8]>),
}
enum Done {
    Saved(String),
    Open(ProjectInfo),
}
pub(super) struct Dialog {
    mode: Mode,
    secret: Zeroizing<String>,
    check: Zeroizing<String>,
    files_only: bool,
    error: String,
    job: Option<Receiver<Result<Done, String>>>,
}
impl Dialog {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            secret: Default::default(),
            check: Default::default(),
            files_only: false,
            error: String::new(),
            job: None,
        }
    }
    pub(super) fn restore(contents: Vec<u8>) -> Self {
        Self::new(Mode::Restore(contents.into()))
    }
    fn submit(&mut self, app: &ForgeApp, ctx: &egui::Context) {
        if self.secret.trim().chars().count() < 10 || self.secret.len() > 512 {
            self.error = "Укажи пароль от 10 символов до 512 байт.".into();
            return;
        }
        if matches!(self.mode, Mode::Export(_)) && *self.secret != *self.check {
            self.error = "Пароли не совпадают.".into();
            return;
        }
        let (Some(store), Some(activity)) = (app.store.clone(), app.android_app.clone()) else {
            self.error = "Хранилище недоступно.".into();
            return;
        };
        self.error.clear();
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        let password = std::mem::take(&mut self.secret);
        self.check.zeroize();
        let files_only = self.files_only;
        let mode = self.mode.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> apkforge_packager::releases::Result<Done> {
                match mode {
                    Mode::Export(project) => {
                        let dir = store.workspace_root().join("exports");
                        fs::create_dir_all(&dir)?;
                        if !fs::symlink_metadata(&dir)?.is_dir() {
                            return Err("Недоступен каталог экспорта".into());
                        }
                        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
                        let prefix: String = project
                            .name
                            .chars()
                            .filter(|c| c.is_alphanumeric() || *c == '-')
                            .take(20)
                            .collect();
                        let filename = format!("APKForge-{prefix}-{now}.backup.zip");
                        let path = dir.join(&filename);
                        backup::export(&store, &project.id, &password, &path)?;
                        let result = android_share::export_file(
                            &activity,
                            &path,
                            &filename,
                            "application/zip",
                            false,
                        );
                        let _ = fs::remove_file(path);
                        result?;
                        Ok(Done::Saved(format!(
                            "Резервная копия в Download/APKForge/{filename}"
                        )))
                    }
                    Mode::Restore(bytes) => Ok(Done::Open(backup::restore(
                        &store, &bytes, &password, files_only,
                    )?)),
                }
            })()
            .map_err(|e| e.to_string());
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
    fn page(&mut self, app: &mut ForgeApp, ui: &mut egui::Ui) -> bool {
        let exporting = matches!(&self.mode, Mode::Export(_));
        ui.heading(if exporting {
            "Резервная копия"
        } else {
            "Восстановить проект"
        });
        if let Some(rx) = &self.job {
            match rx.try_recv() {
                Ok(Ok(Done::Saved(msg))) => {
                    app.status = msg;
                    return false;
                }
                Ok(Ok(Done::Open(project))) => {
                    let name = project.name.clone();
                    if !app.dirty {
                        app.open_project(project);
                    }
                    app.status = format!("Проект «{name}» восстановлен.");
                    return false;
                }
                Ok(Err(e)) => {
                    self.error = e;
                    self.job = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = "Операция прервана.".into();
                    self.job = None;
                }
                Err(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if exporting {
                            "Шифрую и сохраняю архив…"
                        } else {
                            "Проверяю и восстанавливаю копию…"
                        });
                    });
                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                    return true;
                }
            }
        }
        if let Mode::Export(p) = &self.mode {
            ui.strong(&p.name);
        }
        if !self.error.is_empty() {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.error);
        }
        let enter = |ui: &mut egui::Ui, s: &mut Zeroizing<String>, label: &str| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut **s)
                    .desired_width(f32::INFINITY)
                    .password(true)
                    .char_limit(512)
                    .hint_text(label),
            );
            super::system_input::edit(
                ui,
                field,
                &mut **s,
                label,
                super::system_input::Kind::Password,
                512,
            );
        };
        enter(
            ui,
            &mut self.secret,
            if exporting {
                "Пароль · от 10 символов"
            } else {
                "Пароль от резервной копии"
            },
        );
        if exporting {
            enter(ui, &mut self.check, "Повтори пароль");
        } else {
            ui.checkbox(
                &mut self.files_only,
                "Только файлы · создать копию с новым пакетом",
            );
        }
        if design::action(
            ui,
            if exporting {
                "Сохранить защищённый ZIP"
            } else {
                "Восстановить"
            },
            true,
        )
        .clicked()
        {
            self.submit(app, ui.ctx());
        }
        if ui.button("Отмена").clicked() && self.job.is_none() {
            return false;
        }
        ui.separator();
        if exporting {
            design::hint(
                ui,
                "В копию войдут все файлы проекта, переписка, настройки APK, номер сборки, адрес репозитория и ключ подписи, если он уже создан. Сеансы входа APKForge, архив APK и снимки не переносятся.",
            );
            ui.colored_label(
                design::ORANGE,
                "Сохрани пароль отдельно. Без него восстановить ключ невозможно.",
            );
            design::hint(
                ui,
                "Архив появится в Download/APKForge. Для переноса отправь файл в APKForge через «Поделиться» на другом устройстве.",
            );
        } else {
            design::hint(
                ui,
                "Восстанавливай только собственные копии. Прежний ключ и пакет нужны для выпуска обновлений. При совпадении пакетов можно импортировать только исходные файлы.",
            );
        }
        true
    }
}
impl ForgeApp {
    pub(super) fn backup_button(&mut self, ui: &mut egui::Ui, project: &ProjectInfo) {
        if project.legacy {
            return;
        }
        if ui.button("Резервная копия с ключом").clicked() {
            if self.dirty {
                self.status = "Сначала сохрани файл.".into();
                return;
            }
            if self.native_build.is_some() || self.terminal.is_some() {
                self.status = "Дождись завершения сборки и закрой терминал.".into();
                return;
            }
            self.status.clear();
            self.backup = Some(Dialog::new(Mode::Export(project.clone())));
        }
    }
    pub(super) fn backup_view(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let Some(mut dialog) = self.backup.take() else {
            return;
        };
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("transfer"));
        child.shrink_clip_rect(rect);
        if egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                ui.set_min_width(ui.available_width());
                dialog.page(self, ui)
            })
            .inner
        {
            self.backup = Some(dialog);
        } else {
            ui.ctx().request_repaint();
        }
    }
}
