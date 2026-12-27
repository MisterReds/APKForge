use super::{ForgeApp, ProjectInfo, ProjectStore, Tab, design, egui};
use apkforge_core::{Draft, FileChange, content_hash};
use std::{io, time::Duration};

#[derive(Default)]
pub(super) struct Editor {
    /// The saved file identity is changed only after a successful read.
    pub(super) path: String,
    text: String,
    base: String,
    requested: String,
    query: String,
    replacement: String,
    occurrence: usize,
    confirm_delete: Option<String>,
    confirm_discard: bool,
    pub(super) restored: bool,
    conflict: bool,
    draft_due: Option<f64>,
    last_poll: f64,
    active: bool,
    generation: u64,
}

impl Editor {
    fn select(&mut self, path: &str, text: String) {
        self.base = content_hash(text.as_bytes());
        self.text = text;
        self.path = path.into();
        self.requested = path.into();
        self.confirm_delete = None;
        self.confirm_discard = false;
        self.conflict = false;
        self.restored = false;
        self.draft_due = None;
        self.occurrence = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn open(store: &ProjectStore, project: &ProjectInfo) -> io::Result<(Self, String)> {
        let mut editor = Self::default();
        if !project.legacy {
            if let Some(draft) = store.draft(&project.id)? {
                let current = store.read_text(&project.id, &draft.path);
                if current.as_ref().ok() != Some(&draft.text) {
                    editor.conflict =
                        current.map_or(true, |s| content_hash(s.as_bytes()) != draft.base);
                    editor.base = draft.base;
                    editor.text = draft.text;
                    editor.path = draft.path;
                    editor.requested = editor.path.clone();
                    editor.restored = true;
                    return Ok((
                        editor,
                        "Восстановлен черновик. Исходный файл не изменён.".into(),
                    ));
                }
                store.discard_draft(&project.id)?;
                editor.select(&draft.path, draft.text);
                return Ok((editor, "Файл уже сохранён".into()));
            }
        }
        let starter = project.kind.starter_file();
        if let Ok(text) = store.read_text(&project.id, starter) {
            editor.select(starter, text);
        } else {
            for file in store.project_files(&project.id)? {
                if apkforge_core::private_path(&file.path) {
                    continue;
                }
                if let Ok(text) = store.read_text(&project.id, &file.path) {
                    editor.select(&file.path, text);
                    break;
                }
            }
        }
        if editor.path.is_empty() {
            editor.requested = starter.to_owned();
            return Ok((
                editor,
                "Нет текстового файла. Создай его в разделе «Файлы».".into(),
            ));
        }
        Ok((editor, format!("Открыт проект «{}»", project.name)))
    }

    fn draft(&self) -> Draft {
        Draft {
            path: self.path.clone(),
            base: self.base.clone(),
            text: self.text.clone(),
        }
    }
    fn id(&self, project: &str) -> egui::Id {
        egui::Id::unique(("project-source", project, &self.path, self.generation))
    }
}

impl ForgeApp {
    pub(super) fn invalidate_build(&mut self) {
        self.report = None;
        #[cfg(all(
            target_os = "android",
            feature = "native-html-build",
            feature = "qwen-agent"
        ))]
        self.publisher.leave();
        #[cfg(feature = "native-html-build")]
        {
            self.shelf.invalidate();
        }
        #[cfg(all(target_os = "android", feature = "native-html-build"))]
        {
            self.confirm_native_build = None;
        }
    }

    fn changed(&mut self, ctx: &egui::Context) {
        self.dirty = true;
        self.editor.draft_due = Some(ctx.input(|i| i.time) + 0.25);
        ctx.request_repaint_after(Duration::from_millis(265));
        self.invalidate_build();
    }

    pub(super) fn editor_tick(&mut self, ctx: &egui::Context) {
        let (Some(project), Some(store)) = (&self.project, &self.store) else {
            return;
        };
        if project.legacy || self.editor.path.is_empty() {
            return;
        }
        let (time, focus) = ctx.input(|i| (i.time, i.focused));
        let visible = self.tab == Tab::Editor && focus;
        if let Some(due) = self.editor.draft_due {
            if time >= due || !visible {
                self.editor.draft_due = None;
                if let Err(e) = store.save_draft(&project.id, &self.editor.draft()) {
                    self.status = format!("Черновик не сохранён. {e}");
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        let poll = visible && !self.editor.active
            || self.terminal.is_some() && time - self.editor.last_poll >= 2.;
        self.editor.active = visible;
        if !poll {
            return;
        }
        self.editor.last_poll = time;
        let disk = store.read_text(&project.id, &self.editor.path);
        if disk
            .as_ref()
            .is_ok_and(|s| content_hash(s.as_bytes()) == self.editor.base)
        {
            self.editor.conflict = false;
            return;
        }
        self.invalidate_build();
        match disk {
            Ok(text) if !self.dirty => {
                self.editor.select(&self.editor.path.clone(), text);
                self.status = "Открыта обновлённая версия файла".into();
            }
            _ => self.editor.conflict = true,
        }
    }

    fn read_file(&mut self, path: &str) {
        if self.dirty {
            self.status = "Сначала сохрани файл или отмени изменения.".into();
            return;
        }
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        match store.read_text(&project.id, path) {
            Ok(text) => {
                self.editor.select(path, text);
                self.status = format!("Открыт {path}");
            }
            Err(error) => self.status = format!("Ошибка чтения файла «{path}». {error}"),
        }
    }
    #[cfg(feature = "qwen-agent")]
    pub(super) fn load_file(&mut self) {
        self.read_file(&self.editor.path.clone());
        self.invalidate_build();
    }

    fn save_file(&mut self, copy: bool) {
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        let path = if copy {
            self.editor.requested.trim().to_owned()
        } else {
            self.editor.path.clone()
        };
        let result = if copy {
            store.create_file(&project.id, &path, self.editor.text.as_bytes())
        } else {
            store.save_edited(&project.id, &path, &self.editor.base, &self.editor.text)
        };
        match result {
            Ok(()) => {
                self.dirty = false;
                self.editor.draft_due = None;
                self.editor.restored = false;
                self.editor.conflict = false;
                self.editor.confirm_discard = false;
                self.editor.base = content_hash(self.editor.text.as_bytes());
                self.editor.path = path.clone();
                self.editor.requested = path.clone();
                self.status = match store.discard_draft(&project.id) {
                    Ok(()) => format!("Сохранено в {path}"),
                    Err(e) => format!("Файл сохранён. Не удалось очистить черновик. {e}"),
                };
                self.invalidate_build();
            }
            Err(e) => {
                self.status = format!("Не удалось сохранить. {e}");
                if !copy {
                    self.editor.conflict = store
                        .read_text(&project.id, &path)
                        .map_or(true, |s| content_hash(s.as_bytes()) != self.editor.base);
                }
            }
        }
    }

    fn discard_changes(&mut self) {
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        if let Err(e) = store.discard_draft(&project.id) {
            self.status = format!("Не удалось убрать черновик. {e}");
            return;
        }
        self.dirty = false;
        self.editor.draft_due = None;
        self.editor.confirm_discard = false;
        let path = self.editor.path.clone();
        if let Ok(text) = store.read_text(&project.id, &path) {
            self.editor.select(&path, text);
            self.status = "Загружена сохранённая версия".into();
        } else {
            self.open_project(project.clone());
        }
    }

    fn file_action(&mut self, source: &str, change: FileChange<'_>) {
        if self.dirty {
            self.status = "Сохрани открытый файл перед изменением других файлов.".into();
            return;
        }
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        match store.change_file(&project.id, source, change) {
            Err(e) => self.status = format!("Действие с файлом не выполнено. {e}"),
            Ok(()) => {
                let selected = project.clone();
                self.editor.confirm_delete = None;
                self.invalidate_build();
                match change {
                    FileChange::New(path)
                    | FileChange::Rename(path)
                    | FileChange::Duplicate(path) => self.read_file(path),
                    FileChange::Delete => {
                        if source == self.editor.path {
                            self.open_project(selected);
                        }
                        self.status = format!("Файл {source} удалён. Копия осталась в истории.");
                    }
                }
            }
        }
    }

    fn park_draft(&mut self) {
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        match store.save_draft(&project.id, &self.editor.draft()) {
            Err(e) => self.status = format!("Не удалось отложить черновик. {e}"),
            Ok(()) => {
                self.dirty = false;
                self.editor = Editor::default();
                self.project = None;
                self.preview = None;
                self.tab = Tab::Projects;
                self.invalidate_build();
                self.status = "Черновик откроется вместе с проектом.".into();
            }
        }
    }
}

impl ForgeApp {
    fn files_panel(&mut self, ui: &mut egui::Ui, id: &str, read_only: bool) {
        let Some(store) = self.store.clone() else {
            return;
        };
        egui::CollapsingHeader::new("Файлы и настройки")
            .default_open(self.editor.path.is_empty())
            .id_salt(("files", id))
            .show(ui, |ui| {
                match store.project_files(id) {
                    Ok(files) => {
                        egui::ScrollArea::vertical()
                            .max_height(176.)
                            .id_salt("filelist")
                            .show(ui, |ui| {
                                for file in files {
                                    let caption = format!("{}  ·  {} Б", file.path, file.bytes);
                                    if ui
                                        .selectable_label(self.editor.path == file.path, caption)
                                        .clicked()
                                    {
                                        self.editor.requested = file.path.clone();
                                        self.read_file(&file.path);
                                    }
                                }
                            });
                    }
                    Err(e) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, e.to_string());
                    }
                }
                super::system_input::line(
                    ui,
                    &mut self.editor.requested,
                    "Путь к файлу",
                    "Путь, например css/style.css",
                    512,
                );
                let name = self.editor.requested.trim().to_owned();
                let current = self.editor.path.clone();
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Открыть").clicked() {
                        self.read_file(&name);
                    }
                    if !read_only {
                        if ui.button("Создать").clicked() {
                            self.file_action("", FileChange::New(&name));
                        }
                        if !current.is_empty() {
                            if ui.button("Сохранить как").clicked() {
                                self.save_file(true);
                            }
                            if ui.button("Переместить").clicked() {
                                self.file_action(&current, FileChange::Rename(&name));
                            }
                        }
                    }
                });
                if read_only {
                    return;
                }
                design::hint(
                    ui,
                    "Укажи новый путь, чтобы создать файл или переименовать открытый.",
                );
                if let Some(path) = self.editor.confirm_delete.clone() {
                    ui.label(format!("Удалить «{path}»? В истории останется снимок."));
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Отмена").clicked() {
                            self.editor.confirm_delete = None;
                        }
                        if ui.button("Да, удалить").clicked() {
                            self.file_action(&path, FileChange::Delete);
                        }
                    });
                } else if !name.is_empty() && ui.button("Удалить указанный файл").clicked()
                {
                    self.editor.confirm_delete = Some(name);
                }
                ui.separator();
                ui.label("Название проекта");
                super::system_input::line(
                    ui,
                    &mut self.rename_name,
                    "Название проекта",
                    "Название проекта",
                    120,
                );
                if ui.button("Переименовать проект").clicked() {
                    match store.rename_native(id, &self.rename_name) {
                        Ok(()) => {
                            if let Some(p) = &mut self.project {
                                p.name = self.rename_name.trim().into();
                            }
                            self.invalidate_build();
                            self.status = "Название проекта сохранено".into();
                        }
                        Err(e) => self.status = format!("Ошибка переименования. {e}"),
                    }
                }
            });
    }

    fn text_tools(&mut self, ui: &mut egui::Ui, id: egui::Id, read_only: bool) {
        use egui::text::{CCursor, CCursorRange};
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        let mut changed = false;
        ui.collapsing("Поиск и правки", |ui| {
            if super::system_input::line(
                ui,
                &mut self.editor.query,
                "Найти в файле",
                "Найти в файле",
                4096,
            )
            .changed()
            {
                self.editor.occurrence = 0;
            }
            let count = if self.editor.query.is_empty() {
                0
            } else {
                self.editor.text.matches(&self.editor.query).count()
            };
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(count > 0, egui::Button::new("Найти далее"))
                    .clicked()
                {
                    let query = &self.editor.query;
                    if let Some((byte, _)) = self
                        .editor
                        .text
                        .match_indices(query)
                        .nth(self.editor.occurrence % count)
                    {
                        let from = self.editor.text[..byte].chars().count();
                        let to = from + query.chars().count();
                        state.cursor.set_char_range(Some(CCursorRange::two(
                            CCursor::new(from),
                            CCursor::new(to),
                        )));
                        state.clone().store(ui.ctx(), id);
                        ui.memory_mut(|m| m.request_focus(id));
                        self.editor.occurrence = (self.editor.occurrence + 1) % count;
                    }
                }
                ui.small(format!("Найдено {count}"));
            });
            if !read_only {
                super::system_input::line(
                    ui,
                    &mut self.editor.replacement,
                    "Заменить на",
                    "Заменить на",
                    4096,
                );
                if ui
                    .add_enabled(count > 0, egui::Button::new("Заменить все"))
                    .clicked()
                {
                    let len = self.editor.text.len() - count * self.editor.query.len();
                    if len.saturating_add(count.saturating_mul(self.editor.replacement.len()))
                        > 512 * 1024
                    {
                        self.status = "После замены файл превысит 512 КБ.".into();
                    } else {
                        self.editor.text = self
                            .editor
                            .text
                            .replace(&self.editor.query, &self.editor.replacement);
                        self.editor.occurrence = 0;
                        changed = true;
                        self.status = format!("Заменено совпадений — {count}");
                    }
                }
            }
            #[cfg(target_os = "android")]
            if let Some(app) = &self.android_app {
                use crate::clipboard::clipboard;
                let range = state
                    .cursor
                    .char_range()
                    .map(|c| c.as_sorted_char_range())
                    .unwrap_or_else(|| {
                        let n = self.editor.text.chars().count();
                        n.into()..n.into()
                    });
                let mut indices = self.editor.text.char_indices().map(|(i, _)| i);
                let left = indices
                    .nth(range.start.into())
                    .unwrap_or(self.editor.text.len());
                let right = self
                    .editor
                    .text
                    .char_indices()
                    .nth(range.end.into())
                    .map_or(self.editor.text.len(), |(i, _)| i);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(if left == right {
                            "Копировать всё"
                        } else {
                            "Копировать"
                        })
                        .clicked()
                    {
                        let copy = if left == right {
                            &self.editor.text
                        } else {
                            &self.editor.text[left..right]
                        };
                        self.status = match clipboard(app, Some(copy)) {
                            Ok(_) => "Текст скопирован".into(),
                            Err(_) => "Буфер обмена недоступен".into(),
                        };
                    }
                    if !read_only && ui.button("Вставить").clicked() {
                        match clipboard(app, None) {
                            Ok(text)
                                if self.editor.text.len() - (right - left) + text.len()
                                    <= 512 * 1024
                                    && !text.contains('\0') =>
                            {
                                let pos =
                                    self.editor.text[..left].chars().count() + text.chars().count();
                                self.editor.text.replace_range(left..right, &text);
                                state
                                    .cursor
                                    .set_char_range(Some(CCursorRange::one(CCursor::new(pos))));
                                state.clone().store(ui.ctx(), id);
                                changed = true;
                            }
                            Ok(_) => {
                                self.status =
                                    "Файл превысит 512 КБ или содержит двоичные данные.".into()
                            }
                            Err(_) => self.status = "В буфере нет текста.".into(),
                        }
                    }
                });
            }
        });
        if changed {
            self.changed(ui.ctx());
        }
    }

    pub(super) fn render_editor(&mut self, ui: &mut egui::Ui) {
        let Some(project) = self.project.clone() else {
            ui.heading("Редактор");
            design::hint(ui, "Открой проект, чтобы изменить его файлы.");
            if design::action(ui, "К проектам", true).clicked() {
                self.tab = Tab::Projects;
            }
            return;
        };
        let id = &project.id;
        let read_only = project.legacy;
        if ui.available_height() > 360. {
            ui.heading(&project.name);
        }
        if read_only {
            design::hint(ui, "Только чтение");
        }
        if self.editor.restored {
            ui.colored_label(design::ORANGE, "Восстановлен черновик");
        }
        if self.editor.conflict {
            ui.colored_label(
                egui::Color32::LIGHT_RED,
                "Файл изменён или удалён. Можно сохранить правки как копию с новым именем.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !read_only && !self.editor.path.is_empty() && !self.editor.conflict,
                    egui::Button::new(egui::RichText::new("Сохранить").color(design::BG))
                        .fill(design::ORANGE),
                )
                .clicked()
            {
                self.save_file(false);
            }
            self.preview_controls(ui, id, project.kind);
        });
        self.files_panel(ui, id, read_only);
        if self.editor.path.is_empty() {
            return;
        }
        let widget = self.editor.id(id);
        self.text_tools(ui, widget, read_only);
        if self.dirty || self.editor.conflict {
            ui.horizontal_wrapped(|ui| {
                if self.editor.confirm_discard {
                    if ui.button("Оставить").clicked() {
                        self.editor.confirm_discard = false;
                    }
                    if ui.button("Сбросить правки").clicked() {
                        self.discard_changes();
                    }
                } else {
                    if ui.button("Перечитать").clicked() {
                        self.editor.confirm_discard = true;
                    }
                    if self.dirty && ui.button("Отложить").clicked() {
                        self.park_draft();
                    }
                }
            });
            if self.project.is_none() {
                return;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&self.editor.path)
                    .monospace()
                    .color(design::ORANGE),
            );
            if self.dirty {
                ui.small("Изменён");
            } else {
                ui.small(super::history::quantity(
                    self.editor.text.lines().count() as u64,
                    ["строка", "строки", "строк"],
                ));
            }
        });
        #[cfg(target_os = "android")]
        if !read_only {
            let keyboard = ui.button("Ввод Android");
            if super::system_input::edit(
                ui,
                keyboard,
                &mut self.editor.text,
                &self.editor.path,
                super::system_input::Kind::Code,
                512 * 1024,
            )
            .changed()
            {
                self.changed(ui.ctx());
            }
        }
        let size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - 46.).max(180.),
        );
        let html = self.editor.path.ends_with(".html");
        let mut highlight = |ui: &egui::Ui, text: &dyn egui::TextBuffer, width: f32| {
            design::highlight(ui, text.as_str(), width, html)
        };
        let use_highlight = self.editor.text.len() <= 96 * 1024;
        let response = ui
            .add_enabled_ui(!read_only, |ui| {
                let edit = egui::TextEdit::multiline(&mut self.editor.text)
                    .id(widget)
                    .code_editor()
                    .lock_focus(false)
                    .margin(10)
                    .desired_width(f32::INFINITY);
                // Bound syntax layout work for large generated/minified sources.
                let edit = if size.y > 0. && use_highlight {
                    edit.layouter(&mut highlight)
                } else {
                    edit
                };
                ui.add_sized(size, edit)
            })
            .inner;
        if response.changed() {
            self.changed(ui.ctx());
        }
        if !read_only && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
            self.save_file(false);
        }
    }
}
