//! The task screen and the interactive terminal are independent. Only an
//! explicit confirmation sends a copy of the files selected on this screen.
use super::{ForgeApp, ProjectStore, Tab, clipboard, design, egui, history, local_cli};
use apkforge_agent::{
    QwenBridge,
    tasks::{self, Answer, Provider, Request},
};
use apkforge_core::NativeChatMessage;
use apkforge_runtime::account::Action;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};

struct Running {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<Answer, String>>,
    since: f64,
    phase: &'static str,
    updates: Receiver<&'static str>,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(super) struct Agents {
    accounts: bool,
    owner: String,
    provider: Provider,
    drafts: BTreeMap<String, String>,
    input: String,
    recent: bool,
    list: Option<Vec<(String, usize)>>,
    selected: BTreeSet<String>,
    bridge_url: String,
    token: Zeroizing<String>,
    error: String,
    messages: Option<Vec<NativeChatMessage>>,
    clear_history: bool,
    confirmation: Option<Request>,
    running: Option<Running>,
    answer: Option<Answer>,
}

impl Agents {
    pub(super) fn can_show_history(&self) -> bool {
        !self.accounts && !self.active()
    }
    fn active(&self) -> bool {
        self.running.is_some() || self.answer.is_some() || self.confirmation.is_some()
    }
    fn discard(&mut self) {
        self.running = None;
        self.confirmation = None;
        self.answer = None;
        self.list = None;
        self.error.clear();
    }

    pub(super) fn tick(
        &mut self,
        ctx: &egui::Context,
        store: Option<&ProjectStore>,
        notice: &mut String,
        visible: bool,
    ) {
        let Some(pending) = &mut self.running else {
            return;
        };
        for stage in pending.updates.try_iter() {
            pending.phase = stage;
        }
        let result = match pending.rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Disconnected) => Err("Выполнение задачи прервано.".into()),
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(500));
                return;
            }
        };
        self.running = None;
        self.error.clear();
        let provider = self.provider;
        match result {
            Ok(answer) => {
                if let Some(s) = store
                    && let Err(e) = s.append_native_turn(
                        &self.owner,
                        provider.history(),
                        self.input.trim(),
                        &answer.summary,
                    )
                {
                    self.error = format!("Не удалось сохранить историю. {e}");
                }
                self.messages = None;
                self.answer = Some(answer);
                self.input.clear();
                if !visible {
                    *notice = format!("{} ответил. Открой вкладку «Агенты».", provider.name());
                }
            }
            Err(err) => {
                self.error = err;
                if !visible {
                    *notice = format!(
                        "{} не завершил запрос. Подробности во вкладке «Агенты».",
                        provider.name()
                    );
                }
            }
        }
        ctx.request_repaint();
    }

    fn launch(
        &mut self,
        app: &ForgeApp,
        ctx: &egui::Context,
        store: ProjectStore,
        request: Request,
    ) -> Result<(), String> {
        if app.dirty || !request.still_current(&store) {
            return Err("Сохрани актуальную версию и снова проверь состав запроса.".into());
        }
        let provider = request.provider();
        let command = if provider == Provider::Codex {
            Some(app.codex_command()?)
        } else {
            None
        };
        let bridge = if provider == Provider::Bridge {
            Some(
                QwenBridge::new(&self.bridge_url, &self.token)
                    .map_err(|_| "Проверь адрес и токен Qwen Bridge.")?,
            )
        } else {
            None
        };
        let activity = app.android_app.clone().ok_or("Нет доступа к Android.")?;
        let home = app.private_files_path().join("local-qwen");
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let context = ctx.clone();
        let (stage, updates) = mpsc::channel();
        self.running = Some(Running {
            phase: match provider {
                Provider::Qwen => {
                    "Подготавливаю Qwen Code. При первом запуске файлы распаковываются из APK."
                }
                Provider::Bridge => "Подключаюсь к Qwen Bridge…",
                Provider::Codex => "Запускаю Codex…",
            },
            updates,
            rx,
            cancel: cancel.clone(),
            since: ctx.input(|i| i.time),
        });
        std::thread::spawn(move || {
            let result = if let Some(bridge) = bridge {
                request.run_bridge(&store, bridge, &cancel)
            } else {
                command
                    .map(Ok)
                    .unwrap_or_else(|| local_cli::qwen_command(&activity, &home))
                    .and_then(|cmd| {
                        let _ = stage.send("Запускаю процесс агента…");
                        request.run_cli_observed(&store, cmd, &cancel, || {
                            let _ = stage.send("Агент запущен. Жду ответ…");
                            context.request_repaint();
                        })
                    })
            };
            let _ = tx.send(result);
            context.request_repaint();
        });
        self.error.clear();
        Ok(())
    }
    fn confirm(&mut self, ui: &mut egui::Ui, app: &mut ForgeApp, store: &ProjectStore) {
        let Some(r) = self.confirmation.as_ref() else {
            return;
        };
        design::section(ui, "Проверка запроса");
        ui.strong(r.provider().name());
        if self.provider == Provider::Bridge {
            ui.label(self.bridge_url.trim());
        }
        ui.label(r.task());
        ui.separator();
        let mut count = 0;
        for (path, len) in r.files() {
            count += 1;
            ui.horizontal_wrapped(|ui| {
                ui.monospace(path);
                ui.small(format!("{} Б", len));
            });
        }
        if count == 0 {
            ui.label("Исходники не приложены.");
        }
        if r.history_count() > 0 {
            ui.label(format!(
                "Последних сообщений в запросе — {}",
                r.history_count()
            ));
        }
        design::hint(
            ui,
            "Задача и выбранные материалы уйдут провайдеру. Проверь содержимое на пароли и ключи. Действуют условия твоего аккаунта.",
        );
        if design::action(ui, "Отправить запрос", true).clicked() {
            app.status.clear();
            let request = self.confirmation.take().unwrap();
            if let Err(e) = self.launch(app, ui.ctx(), store.clone(), request) {
                self.error = e;
            }
        } else if ui.button("Изменить состав").clicked() {
            self.confirmation = None;
        }
    }
    fn response(&mut self, ui: &mut egui::Ui, app: &mut ForgeApp, store: &ProjectStore) {
        let Some(answer) = &self.answer else { return };
        design::section(ui, &format!("Ответ · {}", self.provider.name()));
        ui.label(&answer.summary);
        if ui.button("Копировать ответ").clicked() {
            app.status = if app
                .android_app
                .as_ref()
                .is_some_and(|a| clipboard::clipboard(a, Some(&answer.summary)).is_ok())
            {
                "Ответ скопирован"
            } else {
                "Не удалось скопировать ответ"
            }
            .into();
        }
        let changes = answer.review.changes();
        if changes.is_empty() {
            if design::action(ui, "Продолжить чат", true).clicked() {
                self.discard();
            }
            return;
        }
        ui.separator();
        ui.strong(format!("Предложено правок — {}", changes.len()));
        design::hint(
            ui,
            "Проект пока не изменён. Нажми на имя файла, чтобы проверить правку.",
        );
        for (diff, data) in changes {
            ui.push_id(&diff.path, |ui| {
                history::diffs(ui, std::slice::from_ref(diff));
                ui.collapsing("Полный текст после правки", |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("proposal")
                        .max_height(265.)
                        .show(ui, |ui| {
                            ui.monospace(String::from_utf8_lossy(data).as_ref());
                        });
                });
            });
        }
        if app.dirty {
            ui.colored_label(
                design::ORANGE,
                "Сначала сохрани файл в редакторе или отложи черновик.",
            );
        } else if design::action(ui, "Сохранить снимок и применить", true).clicked()
        {
            let current = app
                .project
                .as_ref()
                .map(|p| p.id.as_str())
                .unwrap_or_default();
            match answer.review.apply(
                store,
                current,
                &format!("Перед правками {}", self.provider.name()),
            ) {
                Ok(_) => {
                    app.load_file();
                    app.preview = None;
                    app.tab = Tab::Editor;
                    app.status = "Правки применены. Предыдущая версия сохранена в истории.".into();
                    self.discard();
                    return;
                }
                Err(e) => self.error = e.to_string(),
            }
        }
        if ui.button("Отклонить все правки").clicked() {
            self.discard();
            app.status = "Правки отклонены. Проект не изменён.".into();
        }
    }

    fn bridge_setup(&mut self, app: &mut ForgeApp, ui: &mut egui::Ui) {
        design::hint(
            ui,
            "Только для HTML и своего сервера Qwen Bridge. Токен хранится до закрытия APKForge.",
        );
        if super::system_input::line(
            ui,
            &mut self.bridge_url,
            "Адрес Qwen Bridge",
            "https://bridge.example.org",
            512,
        )
        .changed()
        {
            self.token.zeroize();
        }
        ui.horizontal_wrapped(|ui| {
            if !self.token.is_empty() {
                ui.colored_label(design::GREEN, "Токен добавлен");
            }
            if ui.button("Вставить токен").clicked() {
                if let Some(token) = app
                    .android_app
                    .as_ref()
                    .and_then(|a| clipboard::clipboard(a, None).ok())
                {
                    let token = Zeroizing::new(token);
                    if QwenBridge::new(&self.bridge_url, token.trim()).is_ok() {
                        self.token = Zeroizing::new(token.trim().to_owned());
                        self.error.clear();
                    } else {
                        self.error = "Сначала укажи HTTPS-адрес. Проверь токен сервера.".into();
                    }
                } else {
                    self.error = "В буфере обмена нет текста.".into();
                }
            }
            if !self.token.is_empty() && ui.button("Забыть токен").clicked() {
                self.token.zeroize();
            }
        });
    }

    fn chat_history(&mut self, ui: &mut egui::Ui, store: &ProjectStore) {
        ui.collapsing(
            "Переписка на этом устройстве",
            |ui| {
                if self.messages.is_none() {
                    match store.native_chat(&self.owner, self.provider.history()) {
                        Ok(messages) => self.messages = Some(messages),
                        Err(e) => {
                            ui.label(format!("История недоступна. {e}"));
                            return;
                        }
                    }
                }
                let messages = self.messages.as_ref().unwrap();
                if messages.is_empty() {
                    ui.small("В этом чате ещё нет сообщений.");
                    return;
                }
                egui::ScrollArea::vertical()
                    .max_height(310.)
                    .id_salt(("history", &self.owner, self.provider.history()))
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for m in messages {
                            ui.strong(match m.role.as_str() {
                                "user" => "Ты",
                                "assistant" => self.provider.name(),
                                _ => "Ошибка",
                            });
                            ui.label(&m.text);
                        }
                    });
                if self.clear_history {
                    ui.label("Удалить переписку этого агента в проекте на устройстве?");
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Удалить").clicked() {
                            match store.clear_native_chat(&self.owner, self.provider.history()) {
                                Ok(()) => {
                                    self.messages = None;
                                    self.recent = false;
                                    self.clear_history = false;
                                }
                                Err(e) => self.error = e.to_string(),
                            }
                        }
                        if ui.button("Отмена").clicked() {
                            self.clear_history = false;
                        }
                    });
                } else if ui.button("Очистить историю").clicked() {
                    self.clear_history = true;
                }
            },
        );
    }

    fn compose(&mut self, app: &mut ForgeApp, ui: &mut egui::Ui, store: &ProjectStore) {
        let previous = self.provider;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.provider, Provider::Codex, "Codex");
            ui.selectable_value(&mut self.provider, Provider::Qwen, "Qwen");
            ui.selectable_value(&mut self.provider, Provider::Bridge, "Bridge");
        });
        if self.provider != previous {
            self.error.clear();
            self.messages = None;
            self.recent = false;
            self.clear_history = false;
        }
        match self.provider {
            Provider::Bridge => self.bridge_setup(app, ui),
            Provider::Codex => {
                if app.login.connected == Some(true) {
                    ui.colored_label(design::GREEN, "Codex подключён");
                } else {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Войти в Codex").clicked() {
                            app.start_sign_in(Action::Browser);
                        }
                        if ui.button("Проверить вход").clicked() {
                            app.start_sign_in(Action::Check);
                        }
                    });
                    design::hint(ui, "Если уже входил, можешь сразу отправить задачу.");
                }
            }
            Provider::Qwen => {
                if ui.button("Настроить вход в Qwen Code").clicked()
                    && let Err(e) = app.start_qwen(ui.ctx())
                {
                    self.error = e;
                }
                design::hint(
                    ui,
                    "Чат использует провайдера, выбранного в терминале Qwen.",
                );
            }
        }
        if self.list.is_none() {
            match tasks::candidates(store, &self.owner) {
                Ok(list) => {
                    self.selected
                        .retain(|p| list.iter().any(|(path, _)| path == p));
                    self.list = Some(list);
                }
                Err(e) => {
                    self.error = e;
                    return;
                }
            }
        }
        let task = ui.add(
            egui::TextEdit::multiline(&mut self.input)
                .desired_width(f32::INFINITY)
                .desired_rows(4)
                .char_limit(10000)
                .hint_text("Например, добавь кнопку смены темы и объясни правки"),
        );
        super::system_input::edit(
            ui,
            task,
            &mut self.input,
            "Задача для агента",
            super::system_input::Kind::Multiline,
            10000,
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Вставить текст").clicked() {
                if let Some(text) = app
                    .android_app
                    .as_ref()
                    .and_then(|a| clipboard::clipboard(a, None).ok())
                {
                    if text.chars().count() + self.input.chars().count() <= 10000
                        && !text.contains('\0')
                    {
                        self.input.push_str(&text);
                        self.error.clear();
                    } else {
                        self.error = "Допустимо до 10 000 символов.".into();
                    }
                } else {
                    self.error = "В буфере обмена нет текста.".into();
                }
            }
            ui.small(format!("{} / 10 000", self.input.chars().count()));
        });
        let files = self.list.as_ref().unwrap();
        let bytes: usize = files
            .iter()
            .filter(|(p, _)| self.selected.contains(p))
            .map(|(_, n)| *n)
            .sum();
        let mut refresh = false;
        let selected = if self.selected.is_empty() {
            "Без файлов".to_owned()
        } else {
            format!("{} · {} КБ", self.selected.len(), bytes.div_ceil(1024))
        };
        egui::CollapsingHeader::new(format!("Файлы запроса · {selected}"))
            .id_salt("attachments")
            .show(ui, |ui| {
                design::hint(
                    ui,
                    "До 16 текстовых файлов, всего до 96 КБ. Проверь содержимое перед отправкой.",
                );
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Обновить список").clicked() {
                        refresh = true;
                    }
                    if ui.button("Снять выбор").clicked() {
                        self.selected.clear();
                    }
                });
                egui::ScrollArea::vertical()
                    .id_salt("files")
                    .max_height(200.)
                    .show(ui, |ui| {
                        for (path, len) in files {
                            let mut yes = self.selected.contains(path);
                            if ui
                                .checkbox(&mut yes, format!("{path} · {} КБ", len.div_ceil(1024)))
                                .changed()
                            {
                                if yes {
                                    self.selected.insert(path.clone());
                                } else {
                                    self.selected.remove(path);
                                }
                            }
                        }
                    });
            });
        if refresh {
            self.list = None;
        }
        if !self.selected.is_empty() {
            design::hint(
                ui,
                self.selected.iter().cloned().collect::<Vec<_>>().join(", "),
            );
        }
        ui.checkbox(&mut self.recent, "Приложить до 6 последних сообщений");
        if app.dirty {
            ui.colored_label(design::ORANGE, "Сначала сохрани изменения в редакторе.");
            if ui.button("Перейти в редактор").clicked() {
                app.tab = Tab::Editor;
            }
        } else if design::action(ui, "Проверить запрос", true).clicked() {
            self.error.clear();
            if self.provider == Provider::Bridge
                && QwenBridge::new(&self.bridge_url, &self.token).is_err()
            {
                self.error = "Проверь адрес и токен Qwen Bridge.".into();
            } else {
                match Request::prepare(
                    store,
                    &self.owner,
                    self.provider,
                    &self.input,
                    &self.selected,
                    self.recent,
                ) {
                    Ok(request) => {
                        app.status.clear();
                        self.confirmation = Some(request);
                    }
                    Err(e) => self.error = e,
                }
            }
        }
        design::hint(
            ui,
            "Перед отправкой увидишь состав запроса. Правки потребуют твоего подтверждения.",
        );
        self.chat_history(ui, store);
    }

    pub(super) fn show(&mut self, app: &mut ForgeApp, ui: &mut egui::Ui) {
        if app.login.running() || app.terminal.is_some() || !app.terminal_status.is_empty() {
            app.agent_controls(ui);
            return;
        }
        let (Some(store), Some(project)) =
            (app.store.clone(), app.project.clone().filter(|p| !p.legacy))
        else {
            app.agent_controls(ui);
            return;
        };
        if self.active() && self.owner != project.id {
            let source = store.get(&self.owner).ok();
            ui.label("Остался запрос для другого проекта.");
            if let Some(p) = source
                && ui.button(format!("Вернуться к «{}»", p.name)).clicked()
            {
                app.open_project(p);
                app.tab = Tab::Agents;
            }
            if ui.button("Закрыть запрос без изменений").clicked() {
                self.discard();
            }
            return;
        }
        if self.owner != project.id {
            if !self.input.is_empty() {
                self.drafts
                    .insert(self.owner.clone(), std::mem::take(&mut self.input));
            }
            self.owner = project.id.clone();
            self.input = self.drafts.remove(&self.owner).unwrap_or_default();
            self.accounts = false;
            self.recent = false;
            self.list = None;
            self.messages = None;
            self.selected = BTreeSet::from([app.editor.path.clone()]);
            self.clear_history = false;
            self.error.clear();
        }
        if !self.active() {
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.accounts, false, "Чат проекта");
                ui.selectable_value(&mut self.accounts, true, "Вход и терминалы");
            });
            if self.accounts {
                app.agent_controls(ui);
                return;
            }
        }
        design::card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            design::section(ui,&project.name);
            if !self.error.is_empty(){ui.colored_label(egui::Color32::LIGHT_RED,&self.error);}
            if let Some(running)=&self.running{
                let elapsed=(ui.input(|i|i.time)-running.since).max(0.) as u32;
                ui.horizontal(|ui|{
                    ui.spinner();
                    ui.label(format!("{} · {}:{:02}",self.provider.name(),elapsed/60,elapsed%60));
                });
                ui.label(running.phase);
                ui.label(self.input.trim());
                design::hint(ui,"Можно перейти на другие вкладки. Если проект изменится, старые предложения не будут применены.");
                if ui.button(if self.provider==Provider::Bridge{"Перестать ждать ответ"}else{"Остановить запрос"}).clicked(){
                    self.discard();
                    self.error="Ожидание остановлено. Файлы не изменены.".into();
                }
            }else if self.confirmation.is_some(){
                self.confirm(ui,app,&store);
            }else if self.answer.is_some(){
                self.response(ui,app,&store);
            }else{
                self.compose(app,ui,&store);
            }
        });
    }
}
