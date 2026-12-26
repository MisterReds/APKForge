//! Experimental native-only APKForge Android front end.
//! All application source here is Rust: NativeActivity + eframe/egui.
//! The legacy Java/WebView IDE remains in ../legacy/ for feature-by-feature porting.

#[cfg(all(
    target_os = "android",
    any(feature = "native-html-build", feature = "android-bridge-check")
))]
mod android_import;
#[cfg(target_os = "android")]
mod android_insets;
#[cfg(target_os = "android")]
mod android_preview;
#[cfg(target_os = "android")]
mod android_proot;
#[cfg(all(
    target_os = "android",
    any(feature = "native-html-build", feature = "android-bridge-check")
))]
mod android_share;
mod design;
#[cfg(all(
    target_os = "android",
    feature = "native-html-build",
    feature = "qwen-agent"
))]
mod publisher;

#[cfg(feature = "native-html-build")]
fn reserve_version(root: &std::path::Path, id: &str) -> std::io::Result<u32> {
    let dir = root.join("build-versions");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(id);
    let previous = match std::fs::read_to_string(&path) {
        Ok(s) => s
            .parse::<u32>()
            .map_err(|_| std::io::Error::other("Неверный счётчик версии"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 1,
        Err(e) => return Err(e),
    };
    let next = previous
        .checked_add(1)
        .filter(|n| *n <= 2100000000)
        .ok_or_else(|| std::io::Error::other("Исчерпаны номера версий"))?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, next.to_string())?;
    std::fs::rename(temp, path)?;
    Ok(next)
}

use apkforge_core::{ProjectInfo, ProjectKind, ProjectStore};
use eframe::egui;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Projects,
    Editor,
    History,
    Build,
    Agents,
    Linux,
}

#[cfg(all(target_os = "android", feature = "native-html-build"))]
type NativeBuildResult = (String, Result<PathBuf, String>);

#[cfg(all(target_os = "android", feature = "native-html-build"))]
fn build_native_worker(
    root: &std::path::Path,
    project_id: &str,
    cfg: apkforge_runtime::PRootConfig,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let store = ProjectStore::open(root)?;
    let project = store.get(project_id)?;
    if project.legacy || project.kind != ProjectKind::Rust {
        return Err("Сборка требует редактируемый Rust-проект".into());
    }
    let output = root.join("builds");
    std::fs::create_dir_all(&output)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let stage = output.join(format!("native-stage-{nonce:x}"));
    std::fs::create_dir(&stage)?;
    let result = (|| {
        let files = store.project_files(project_id)?;
        if files.len() > 150 {
            return Err("Слишком много файлов в Rust-проекте".into());
        }
        let mut total = 0usize;
        // Preserve source layout and local path dependencies, but don't import
        // Cargo config, transient build output or dotfiles into the build.
        for file in files.iter().filter(|file| {
            file.path.split('/').all(|part| !part.starts_with('.'))
                && !file.path.starts_with("target/")
                && !file.path.starts_with("apkforge-target/")
        }) {
            let bytes = store.read_binary_bounded(project_id, &file.path, 512 * 1024)?;
            total += bytes.len();
            if total > 6 * 1024 * 1024 {
                return Err("Исходники Rust-проекта превышают 6 МБ".into());
            }
            let dest = stage.join(&file.path);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(dest, bytes)?;
        }
        cfg.compile_native_activity(&stage)?;
        let unsigned = stage.join("unsigned.apk");
        apkforge_packager::build_native_version(
            &store,
            project_id,
            stage.join("libforge_project.so"),
            &unsigned,
            reserve_version(root, project_id)?,
        )?;
        let signed_stage = stage.join("signed.apk");
        apkforge_packager::sign_project_apk(
            &unsigned,
            &signed_stage,
            root.join("project-signing"),
            project_id,
        )?;
        let signed = output.join(format!("{project_id}.apk"));
        std::fs::rename(signed_stage, &signed)?;
        Ok(signed)
    })();
    let _ = std::fs::remove_dir_all(stage);
    result
}

pub struct ForgeApp {
    #[cfg(all(
        target_os = "android",
        feature = "native-html-build",
        feature = "qwen-agent"
    ))]
    publisher: publisher::Publisher,
    store: Option<ProjectStore>,
    tab: Tab,
    project: Option<ProjectInfo>,
    new_name: String,
    rename_name: String,
    editor_path: String,
    editor_text: String,
    dirty: bool,
    report: Option<apkforge_core::ProjectReport>,
    chat_provider: &'static str,
    #[cfg(feature = "native-html-build")]
    private_root: PathBuf,
    #[cfg(feature = "native-html-build")]
    generated_apk: Option<PathBuf>,
    #[cfg(all(target_os = "android", feature = "native-html-build"))]
    native_build: Option<std::sync::mpsc::Receiver<NativeBuildResult>>,
    #[cfg(all(target_os = "android", feature = "native-html-build"))]
    confirm_native_build: Option<String>,
    #[cfg(target_os = "android")]
    window_insets: Option<(egui::Vec2, [i32; 4])>,
    #[cfg(target_os = "android")]
    ime: (i32, f64),
    #[cfg(target_os = "android")]
    android_app: Option<winit::platform::android::activity::AndroidApp>,
    status: String,
    linux_status: String,
    linux_result: Option<std::sync::mpsc::Receiver<String>>,
    terminal: Option<apkforge_runtime::TerminalSession>,
    terminal_screen: String,
    terminal_command: String,
    terminal_status: String,
    toolchain_status: String,
    #[cfg(target_os = "android")]
    toolchain_job: Option<std::sync::mpsc::Receiver<(bool, String)>>,
    #[cfg(all(target_os = "android", feature = "native-html-build"))]
    imported_asset:
        Option<std::sync::mpsc::Receiver<Result<Option<android_import::ImportedAsset>, String>>>,
    preview: Option<apkforge_preview::PreviewHandle>,
    #[cfg(feature = "qwen-agent")]
    qwen_bridge_url: String,
    #[cfg(feature = "qwen-agent")]
    qwen_bridge_token: String,
    #[cfg(feature = "qwen-agent")]
    qwen_prompt: String,
    #[cfg(feature = "qwen-agent")]
    qwen_result: Option<std::sync::mpsc::Receiver<(String, String, bool)>>,
    #[cfg(feature = "qwen-agent")]
    qwen_busy: bool,
}

impl ForgeApp {
    pub fn new(root: PathBuf) -> Self {
        let (store, status) = match ProjectStore::open(&root) {
            Ok(store) => (Some(store), String::new()),
            Err(error) => (None, format!("Невозможно открыть рабочую папку: {error}")),
        };
        Self {
            #[cfg(all(
                target_os = "android",
                feature = "native-html-build",
                feature = "qwen-agent"
            ))]
            publisher: Default::default(),
            store,
            tab: Tab::Projects,
            project: None,
            new_name: String::new(),
            rename_name: String::new(),
            editor_path: String::new(),
            editor_text: String::new(),
            dirty: false,
            report: None,
            chat_provider: "chatgpt",
            #[cfg(feature = "native-html-build")]
            private_root: root,
            #[cfg(feature = "native-html-build")]
            generated_apk: None,
            #[cfg(all(target_os = "android", feature = "native-html-build"))]
            native_build: None,
            #[cfg(all(target_os = "android", feature = "native-html-build"))]
            confirm_native_build: None,
            #[cfg(target_os = "android")]
            window_insets: None,
            #[cfg(target_os = "android")]
            ime: (0, 0.),
            #[cfg(target_os = "android")]
            android_app: None,
            status,
            linux_status: "Не проверено".into(),
            linux_result: None,
            terminal: None,
            terminal_screen: String::new(),
            terminal_command: String::new(),
            terminal_status: String::new(),
            toolchain_status: String::new(),
            #[cfg(target_os = "android")]
            toolchain_job: None,
            #[cfg(all(target_os = "android", feature = "native-html-build"))]
            imported_asset: None,
            preview: None,
            #[cfg(feature = "qwen-agent")]
            qwen_bridge_url: String::new(),
            #[cfg(feature = "qwen-agent")]
            qwen_bridge_token: String::new(),
            #[cfg(feature = "qwen-agent")]
            qwen_prompt: String::new(),
            #[cfg(feature = "qwen-agent")]
            qwen_result: None,
            #[cfg(feature = "qwen-agent")]
            qwen_busy: false,
        }
    }

    fn create(&mut self, kind: ProjectKind) {
        if self.dirty {
            self.status = "Сохрани изменения во вкладке «Код» перед созданием проекта.".into();
            return;
        }
        let Some(store) = &self.store else {
            self.status = "Хранилище недоступно".into();
            return;
        };
        let name = if self.new_name.trim().is_empty() {
            "Новый проект"
        } else {
            self.new_name.trim()
        };
        match store.create(name, kind) {
            Ok(project) => {
                self.new_name.clear();
                self.open_project(project);
            }
            Err(error) => self.status = format!("Ошибка создания: {error}"),
        }
    }

    fn open_project(&mut self, project: ProjectInfo) {
        self.report = None;
        #[cfg(all(
            target_os = "android",
            feature = "native-html-build",
            feature = "qwen-agent"
        ))]
        self.publisher.leave();
        self.preview = None; // revoke token for prior project immediately
        #[cfg(feature = "native-html-build")]
        {
            self.generated_apk = None;
        }
        #[cfg(all(target_os = "android", feature = "native-html-build"))]
        {
            self.confirm_native_build = None;
        }
        let store = self.store.as_ref().expect("store exists");
        let starter = project.kind.starter_file();
        let (path, result) = match store.read_text(&project.id, starter) {
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && project.kind == ProjectKind::Rust =>
            {
                ("Cargo.toml", store.read_text(&project.id, "Cargo.toml"))
            }
            content => (starter, content),
        };
        match result {
            Ok(content) => {
                self.editor_text = content;
                self.editor_path = path.into();
                self.report = None;
                self.dirty = false;
                self.status = format!("Открыт проект: {}", project.name);
                self.rename_name = project.name.clone();
                self.project = Some(project);
                self.tab = Tab::Editor;
            }
            Err(error) => self.status = format!("Ошибка открытия: {error}"),
        }
    }

    fn load_file(&mut self) {
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        match store.read_text(&project.id, &self.editor_path) {
            Ok(content) => {
                self.editor_text = content;
                self.report = None;
                self.dirty = false;
                self.status = format!("Открыт файл: {}", self.editor_path);
            }
            Err(error) => self.status = format!("Ошибка чтения: {error}"),
        }
    }

    fn save_file(&mut self) {
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            return;
        };
        match store.write_text(&project.id, &self.editor_path, &self.editor_text) {
            Ok(()) => {
                self.report = None;
                self.dirty = false;
                self.status = format!("Сохранено: {}", self.editor_path);
            }
            Err(error) => self.status = format!("Ошибка сохранения: {error}"),
        }
    }

    fn render_projects(&mut self, ui: &mut egui::Ui) {
        design::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            design::project_hero(ui);
            ui.add(
                egui::TextEdit::singleline(&mut self.new_name)
                    .margin(egui::Margin::symmetric(12, 11))
                    .desired_width(f32::INFINITY)
                    .hint_text("Название проекта"),
            );
            let w = (ui.available_width() - ui.spacing().item_spacing.x) / 2.;
            ui.horizontal(|ui| {
                if ui
                    .add_sized(
                        [w, 44.],
                        egui::Button::new(
                            egui::RichText::new("+  HTML")
                                .font(design::title(15.))
                                .color(design::BG),
                        )
                        .fill(design::ORANGE)
                        .stroke(egui::Stroke::NONE),
                    )
                    .clicked()
                {
                    self.create(ProjectKind::Html);
                }
                if ui
                    .add_sized(
                        [w, 44.],
                        egui::Button::new(egui::RichText::new("+  Rust").font(design::title(15.))),
                    )
                    .clicked()
                {
                    self.create(ProjectKind::Rust);
                }
            });
        });
        ui.add_space(9.);
        let entries = self.store.as_ref().map(ProjectStore::list);
        ui.horizontal(|ui| {
            design::section(ui, "Мои проекты");
            if let Some(Ok(list)) = &entries {
                ui.label(
                    egui::RichText::new(list.len().to_string())
                        .color(design::MUTED)
                        .size(14.),
                );
            }
        });
        match entries {
            Some(Ok(projects)) if projects.is_empty() => {
                design::card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong("Здесь появятся твои проекты");
                    design::hint(
                        ui,
                        "Начни с HTML. Для первой сборки не нужны интернет и компилятор.",
                    );
                });
            }
            Some(Ok(projects)) => {
                for project in projects {
                    let (open, export) = design::project_row(ui, &project);
                    if open && self.dirty {
                        self.status =
                            "Сохрани изменения во вкладке «Код» перед сменой проекта.".into();
                    } else if open {
                        self.open_project(project.clone());
                    }
                    #[cfg(all(target_os = "android", feature = "native-html-build"))]
                    if export {
                        if let Some(app) = &self.android_app {
                            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                                let export_dir = self.private_root.join("exports");
                                std::fs::create_dir_all(&export_dir)?;
                                let name = format!("{}-source.zip", project.id);
                                let target = export_dir.join(&name);
                                apkforge_core::zip_project::export_project_zip(
                                    self.store.as_ref().ok_or("store missing")?,
                                    &project.id,
                                    &target,
                                )?;
                                android_share::export_file(
                                    app,
                                    &target,
                                    &name,
                                    "application/zip",
                                    false,
                                )?;
                                Ok(())
                            })();
                            self.status = match result {
                                Ok(()) => "ZIP проекта экспортирован в Downloads/APKForge".into(),
                                Err(error) => format!("Не удалось экспортировать ZIP: {error}"),
                            };
                        }
                    }
                    if project.legacy
                        && ui.button("Создать Rust-копию для редактирования").clicked()
                    {
                        let imported = self
                            .store
                            .as_ref()
                            .expect("store exists")
                            .import_legacy_project(&project.id);
                        match imported {
                            Ok(copy) => {
                                self.open_project(copy);
                                self.status = "Скопировано без изменения исходного проекта.".into();
                            }
                            Err(e) => self.status = format!("Не удалось импортировать: {e}"),
                        }
                    }
                }
            }
            Some(Err(error)) => {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("Ошибка: {error}"));
            }
            None => {
                ui.colored_label(egui::Color32::LIGHT_RED, "Хранилище недоступно");
            }
        }
        ui.add_space(4.);
        ui.collapsing("Как импортировать ZIP", |ui| {
            design::hint(ui,"В файловом менеджере выдели ZIP и выбери «Поделиться» → APKForge Preview. В корне архива должен быть index.html или Cargo.toml.");
        });
    }

    fn render_editor(&mut self, ui: &mut egui::Ui) {
        let Some(project) = &self.project else {
            ui.heading("Редактор");
            design::hint(ui, "Открой проект, чтобы изменить его файлы.");
            if design::action(ui, "К проектам", true).clicked() {
                self.tab = Tab::Projects;
            }
            return;
        };
        let id = project.id.clone();
        let kind = project.kind;
        let read_only = project.legacy;
        #[cfg(feature = "qwen-agent")]
        let read_only = read_only || self.qwen_busy;
        if ui.available_height() > 360. {
            ui.heading(&project.name);
        }
        if read_only {
            design::hint(ui, "Только чтение");
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !read_only,
                    egui::Button::new(egui::RichText::new("Сохранить").color(design::BG))
                        .fill(design::ORANGE),
                )
                .clicked()
            {
                self.save_file();
            }
            if kind == ProjectKind::Html {
                if ui.button("Просмотр").clicked() {
                    if self.dirty {
                        self.status = "Сохрани текущие изменения перед предпросмотром".into();
                    } else if let Some(store) = &self.store {
                        match apkforge_preview::start(store.clone(), &id) {
                            Ok(preview) => {
                                #[cfg(target_os = "android")]
                                let launched = self
                                    .android_app
                                    .as_ref()
                                    .ok_or("Android Activity не создана")
                                    .and_then(|app| {
                                        android_preview::open_browser(app, &preview.url)
                                            .map_err(|_| "Не удалось открыть системный браузер")
                                    });
                                #[cfg(not(target_os = "android"))]
                                let launched: Result<(), &str> =
                                    Err("Предпросмотр браузера доступен только на Android");
                                match launched {
                                    Ok(()) => {
                                        self.status =
                                            "Предпросмотр открыт через системный браузер".into();
                                        self.preview = Some(preview);
                                    }
                                    Err(err) => self.status = err.into(),
                                }
                            }
                            Err(error) => self.status = format!("Предпросмотр: {error}"),
                        }
                    }
                }
                if self.preview.is_some() && ui.button("Стоп").clicked() {
                    self.preview = None;
                    self.status = "Предпросмотр закрыт".into();
                }
            }
        });
        ui.collapsing("Файлы и настройки", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.editor_path).desired_width(153.));
                if ui.button("Открыть").clicked() {
                    if self.dirty {
                        self.status = "Сначала сохрани файл.".into();
                    } else {
                        self.load_file();
                    }
                }
            });
            if !read_only {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Переименовать проект:");
                    ui.add(egui::TextEdit::singleline(&mut self.rename_name));
                    if ui.button("Изменить название").clicked() {
                        if let (Some(store), Some(project)) = (&self.store, &mut self.project) {
                            match store.rename_native(&project.id, &self.rename_name) {
                                Ok(()) => {
                                    project.name = self.rename_name.trim().into();
                                    self.status = "Название сохранено".into();
                                }
                                Err(e) => self.status = format!("Ошибка: {e}"),
                            }
                        }
                    }
                });
            }
            let files = self.project.as_ref().and_then(|project| {
                self.store
                    .as_ref()
                    .map(|store| store.project_files(&project.id))
            });
            if let Some(files) = files {
                ui.collapsing("Файлы проекта", |ui| {
                    match files {
                        Ok(files) => {
                            for file in files {
                                let caption = format!("{}  ({} байт)", file.path, file.bytes);
                                if ui
                                    .selectable_label(self.editor_path == file.path, caption)
                                    .clicked()
                                {
                                    // Never throw away unsaved edits silently.
                                    if self.dirty {
                                        self.status =
                                            "Сначала сохрани изменения текущего файла".into();
                                    } else {
                                        self.editor_path = file.path;
                                        self.load_file();
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            ui.colored_label(
                                egui::Color32::LIGHT_RED,
                                format!("Не удалось получить список: {e}"),
                            );
                        }
                    }
                });
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&self.editor_path)
                    .monospace()
                    .color(design::ORANGE),
            );
            if self.dirty {
                ui.small("Изменён");
            } else {
                ui.small(format!("Строк: {}", self.editor_text.lines().count()));
            }
        });
        let size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - 44.).max(180.),
        );
        let html = self.editor_path.ends_with(".html");
        let mut highlight = |ui: &egui::Ui, text: &dyn egui::TextBuffer, width: f32| {
            design::highlight(ui, text.as_str(), width, html)
        };
        let response = ui
            .add_enabled_ui(!read_only, |ui| {
                ui.add_sized(
                    size,
                    egui::TextEdit::multiline(&mut self.editor_text)
                        .id(egui::Id::unique(("project-source", &id, &self.editor_path)))
                        .code_editor()
                        .lock_focus(false)
                        .margin(12)
                        .layouter(&mut highlight)
                        .desired_width(f32::INFINITY),
                )
            })
            .inner;
        if response.changed() {
            #[cfg(all(
                target_os = "android",
                feature = "native-html-build",
                feature = "qwen-agent"
            ))]
            self.publisher.leave();
            self.dirty = true;
            self.report = None;
            #[cfg(feature = "native-html-build")]
            {
                self.generated_apk = None;
            }
        }
    }

    #[cfg(feature = "native-html-build")]
    fn build_html_apk(&mut self) {
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            self.status = "Сначала выбери проект на вкладке «Проекты».".into();
            return;
        };
        if project.kind != ProjectKind::Html {
            self.status = "Rust-проекты требуют отдельный Android toolchain.".into();
            return;
        }
        if self.dirty {
            self.status = "Перед сборкой сначала сохрани текущий файл.".into();
            return;
        }
        self.generated_apk = None;
        // A stable application ID is derived from the project's permanent ID.
        // Never reuse APKForge's own package ID for user-generated projects.
        let package_id = format!("org.apkforge.generated.{}", project.id.replace('-', ""));
        let output_dir = self.private_root.join("builds");
        let unsigned = output_dir.join(format!("{}.unsigned.apk", project.id));
        let signed = output_dir.join(format!("{}.apk", project.id));
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            std::fs::create_dir_all(&output_dir)?;
            apkforge_packager::build_html_version(
                store,
                &project.id,
                include_bytes!("../assets/html-runtime.apk"),
                &unsigned,
                &package_id,
                &project.name,
                reserve_version(&self.private_root, &project.id)?,
            )?;
            apkforge_packager::sign_project_apk(
                &unsigned,
                &signed,
                self.private_root.join("project-signing"),
                &project.id,
            )?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.generated_apk = Some(signed.clone());
                self.status = "APK подписан и готов к экспорту.".into();
            }
            Err(error) => self.status = format!("Сборка APK не удалась: {error}"),
        }
    }

    #[cfg(all(target_os = "android", feature = "native-html-build"))]
    fn start_native_build(&mut self, ctx: &egui::Context) {
        let (Some(project), Some(store)) = (&self.project, &self.store) else {
            return;
        };
        if self.native_build.is_some() || self.toolchain_job.is_some() || self.terminal.is_some() {
            self.status =
                "Перед сборкой заверши сборку, установку инструментов или сеанс терминала.".into();
            return;
        }
        if self.dirty {
            self.status = "Сначала сохрани изменения.".into();
            return;
        }
        if project.legacy {
            self.status = "Сначала создай редактируемую копию старого проекта.".into();
            return;
        }
        let cfg = match self.proot_config() {
            Ok(cfg) => cfg,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let project_id = project.id.clone();
        let root = store.workspace_root().to_path_buf();
        let repaint = ctx.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = build_native_worker(&root, &project_id, cfg).map_err(|e| e.to_string());
            let _ = tx.send((project_id, result));
            repaint.request_repaint();
        });
        self.generated_apk = None;
        self.native_build = Some(rx);
        self.status = "Компилирую Rust в ARM64 APK…".into();
    }

    fn render_build(&mut self, ui: &mut egui::Ui) {
        #[cfg(all(
            target_os = "android",
            feature = "native-html-build",
            feature = "qwen-agent"
        ))]
        if self.publisher.open {
            if let Some(app) = &self.android_app {
                self.publisher.render(ui, app, &self.private_root);
            }
            return;
        }
        ui.heading("Сборка APK");
        let Some(project) = self.project.as_ref() else {
            ui.label("Сначала выбери или создай проект.");
            if ui.button("Открыть проекты").clicked() {
                self.tab = Tab::Projects;
            }
            return;
        };
        design::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            design::section(ui, &project.name);
            design::hint(
                ui,
                match project.kind {
                    ProjectKind::Html => {
                        "Проверка index.html и локальных ресурсов без запуска JavaScript."
                    }
                    ProjectKind::Rust => "Проверка Cargo.toml и пути к библиотеке без компиляции.",
                },
            );
        });
        if self.dirty {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Сначала сохрани изменения в редакторе.",
            );
            return;
        }
        if design::action(ui, "Проверить проект", false).clicked() {
            self.report = None;
            if let Some(store) = &self.store {
                match store.check_project(&project.id) {
                    Ok(report) => {
                        self.status = "Проверены сохранённые файлы.".into();
                        self.report = Some(report);
                    }
                    Err(e) => self.status = format!("Не удалось проверить проект: {e}"),
                }
            }
        }
        if let Some(report) = &self.report {
            ui.small(format!("Файлов в проекте: {}", report.files));
            if report.errors.is_empty() {
                ui.colored_label(
                    egui::Color32::LIGHT_GREEN,
                    "Статическая проверка прошла без ошибок.",
                );
            }
            for error in &report.errors {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
            for warning in &report.warnings {
                ui.colored_label(egui::Color32::YELLOW, warning);
            }
            if report.omitted > 0 {
                ui.small(format!("Ещё сообщений: {}", report.omitted));
            }
        }
        ui.separator();
        #[cfg(feature = "native-html-build")]
        {
            let kind = self.project.as_ref().map(|p| p.kind);
            if kind == Some(ProjectKind::Html) {
                ui.label("HTML-приложение откроется в системном WebView.");
                if design::action(ui, "Собрать и подписать APK", true).clicked() {
                    self.build_html_apk();
                }
            }
            #[cfg(target_os = "android")]
            if kind == Some(ProjectKind::Rust) {
                ui.label("Rust NativeActivity → ARM64 APK. Нужны Debian, Android NDK и Rust Android target на вкладке «Linux».");
                ui.label(
                    "Cargo работает без сети. Поддерживаются зависимости внутри проекта и из локального кэша Cargo.",
                );
                if ui
                    .add_enabled(
                        self.native_build.is_none(),
                        egui::Button::new("Собрать Rust APK"),
                    )
                    .clicked()
                {
                    self.confirm_native_build = self.project.as_ref().map(|p| p.id.clone());
                }
                if self.confirm_native_build.as_ref() == self.project.as_ref().map(|p| &p.id)
                    && self.confirm_native_build.is_some()
                {
                    ui.colored_label(egui::Color32::YELLOW,
                        "Cargo может выполнить код проекта и зависимостей на телефоне. PRoot не изолирует данные APKForge. Собирай только то, чему доверяешь.");
                    ui.horizontal(|ui| {
                        if ui.button("Подтвердить сборку").clicked() {
                            self.confirm_native_build = None;
                            self.start_native_build(ui.ctx());
                        }
                        if ui.button("Отмена").clicked() {
                            self.confirm_native_build = None;
                        }
                    });
                }
            }
            if let Some(path) = &self.generated_apk {
                design::card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.colored_label(design::GREEN, "APK готов");
                    if let Ok(metadata) = path.metadata() {
                        ui.small(format!(
                            "Подписан  ·  {:.1} КБ",
                            metadata.len() as f64 / 1024.
                        ));
                    }
                });
                #[cfg(target_os = "android")]
                ui.horizontal_wrapped(|ui| {
                    if ui.button("В загрузки").clicked() {
                        if let Some(app) = &self.android_app {
                            let output = android_share::export_signed_apk(
                                app,
                                path,
                                &format!(
                                    "{}.apk",
                                    self.project
                                        .as_ref()
                                        .map_or("apkforge-project", |p| p.id.as_str())
                                ),
                                false,
                            );
                            self.status = match output {
                                Ok(()) => "APK экспортирован в Downloads/APKForge.".into(),
                                Err(e) => format!("Не удалось экспортировать: {e}"),
                            };
                        }
                    }
                    if ui.button("Установить APK").clicked() {
                        if let Some(app) = &self.android_app {
                            let output = android_share::export_signed_apk(
                                app,
                                path,
                                &format!(
                                    "{}.apk",
                                    self.project
                                        .as_ref()
                                        .map_or("apkforge-project", |p| p.id.as_str())
                                ),
                                true,
                            );
                            self.status = match output {
                                Ok(()) => {
                                    "Экспорт завершён. Открыт системный установщик Android.".into()
                                }
                                Err(e) => format!("Ошибка экспорта или запуска установки: {e}"),
                            };
                        }
                    }
                });
                #[cfg(all(target_os = "android", feature = "qwen-agent"))]
                if design::action(ui, "Опубликовать на GitHub", false).clicked() {
                    if let Some(project) = self.project.as_ref() {
                        self.publisher
                            .start(&self.private_root, &project.id, &project.name, path);
                    }
                }
                #[cfg(not(target_os = "android"))]
                ui.colored_label(
                    egui::Color32::YELLOW,
                    "Экспорт и установка доступны только на Android.",
                );
            }
        }
        #[cfg(not(feature = "native-html-build"))]
        ui.label(
            "Rust HTML packager доступен в отдельном модуле; функция не включена в эту сборку.",
        );
        ui.separator();
        ui.label(
            "Сохранение в «Загрузки» доступно с Android 10. Установку нужно подтвердить в системе.",
        );
    }

    #[cfg(target_os = "android")]
    fn proot_config(&self) -> Result<apkforge_runtime::PRootConfig, String> {
        let files = self.private_files_path();
        let app = self
            .android_app
            .as_ref()
            .ok_or("Android Activity not initialized")?;
        let native = android_proot::native_libraries(app)
            .map_err(|e| format!("Не удалось определить nativeLibraryDir: {e}"))?;
        Ok(apkforge_runtime::PRootConfig {
            rootfs: files.join("arm64-linux/rootfs"),
            proot_executable: native.join("libapkproot.so"),
            loader_library: native.join("libapkprootloader.so"),
            native_library_dir: native,
            runtime_dir: files.join("arm64-linux"),
            cache_dir: files
                .parent()
                .map(|p| p.join("cache"))
                .unwrap_or_else(|| files.join("cache")),
            app_files_dir: files,
        })
    }

    #[cfg(target_os = "android")]
    fn start_toolchain_task(&mut self, task: apkforge_runtime::ToolchainTask) {
        #[cfg(feature = "native-html-build")]
        if self.native_build.is_some() {
            self.toolchain_status = "Дождись завершения сборки Rust APK.".into();
            return;
        }
        if self.toolchain_job.is_some() {
            self.toolchain_status = "Установка уже выполняется".into();
            return;
        }
        if self.terminal.is_some() {
            self.toolchain_status = "Перед установкой закрой интерактивный терминал".into();
            return;
        }
        let config = match self.proot_config() {
            Ok(config) => config,
            Err(error) => {
                self.toolchain_status = format!("PRoot: {error}");
                return;
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let report = |status: String| {
                let _ = tx.send((false, status));
            };
            let result = config.install_toolchain(task, report);
            let terminal = match result {
                Ok(()) => format!(
                    "Установка {} завершена; проверь версии в терминале.",
                    task.description()
                ),
                Err(error) => format!("Установка {} не завершена: {error}", task.description()),
            };
            let _ = tx.send((true, terminal));
        });
        self.toolchain_job = Some(rx);
        self.toolchain_status = format!(
            "Установка {} запущена. Не закрывай APKForge.",
            task.description()
        );
    }

    fn render_linux(&mut self, ui: &mut egui::Ui) {
        ui.heading("Linux");
        design::hint(ui, "Debian ARM64  /  PRoot");
        let files = self.private_files_path();
        let root = files.join("arm64-linux/rootfs");
        let ready = root.join(".apkforge-ready").is_file() && root.join("bin/bash").exists();
        let has_rust = std::fs::symlink_metadata(root.join("usr/bin/cargo")).is_ok();
        let has_java = std::fs::symlink_metadata(root.join("usr/bin/javac")).is_ok();
        let sdk = root
            .join("opt/android/sdk/platforms/android-35/android.jar")
            .is_file()
            && root
                .join("opt/android/sdk/build-tools/37.0.0/lib/d8.jar")
                .is_file();
        let ndk = root.join("opt/android/ndk/source.properties").is_file();
        let gradle = root.join("opt/gradle/gradle-8.14.3/bin/gradle").is_file();
        design::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for (name, found) in [
                ("Debian ARM64", ready),
                ("Rust / Cargo", has_rust),
                ("JDK", has_java),
                ("Android SDK", sdk),
                ("Android NDK", ndk),
                ("Gradle 8.14.3", gradle),
            ] {
                ui.horizontal(|ui| {
                    ui.label(name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(
                            if found { design::GREEN } else { design::MUTED },
                            if found { "Готово" } else { "Нет" },
                        );
                    });
                });
            }
        });
        ui.label("Debian импортируется через Android «Поделиться» → APKForge (tar.gz с правильным SHA-256).");
        ui.small("PTY и компиляторы запускаются в Debian через PRoot от UID APKForge; это не отдельная изоляция.");
        #[cfg(target_os = "android")]
        {
            let can_install = ready && self.toolchain_job.is_none() && self.terminal.is_none();
            let mut requested = None;
            ui.separator();
            ui.strong("Установить локальные инструменты по требованию");
            ui.small("Компиляторы занимают гигабайты на телефоне и требуют свободного места и интернета.");
            ui.horizontal_wrapped(|ui| {
                use apkforge_runtime::ToolchainTask;
                for (task, name) in [
                    (
                        ToolchainTask::DebianCompilers,
                        "1. Rust, JDK, Clang, Node.js",
                    ),
                    (ToolchainTask::AndroidSdk, "2. Android SDK"),
                    (ToolchainTask::AndroidNdk, "3. Android NDK"),
                    (ToolchainTask::ModernGradle, "4. Gradle 8.14.3"),
                    (
                        ToolchainTask::RustAndroidTarget,
                        "5. Rust Android target + cargo-ndk",
                    ),
                    (ToolchainTask::Node22, "6. Node.js 22"),
                    (ToolchainTask::CodexCli, "7. Codex CLI"),
                    (ToolchainTask::QwenCli, "8. Qwen Code CLI"),
                ] {
                    if ui
                        .add_enabled(can_install, egui::Button::new(name))
                        .clicked()
                    {
                        requested = Some(task);
                    }
                }
            });
            if let Some(task) = requested {
                self.start_toolchain_task(task);
            }
            let mut finished = false;
            if let Some(events) = &self.toolchain_job {
                for _ in 0..12 {
                    match events.try_recv() {
                        Ok((final_event, message)) => {
                            self.toolchain_status = message;
                            if final_event {
                                finished = true;
                                break;
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            finished = true;
                            self.toolchain_status = "Установщик неожиданно завершился".into();
                            break;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    }
                }
                if !finished {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(320));
                }
            }
            if finished {
                self.toolchain_job = None;
            }
            if !self.toolchain_status.is_empty() {
                ui.label(&self.toolchain_status);
            }
        }

        #[cfg(target_os = "android")]
        if self.terminal.is_none()
            && ui
                .add_enabled(
                    ready,
                    egui::Button::new("Открыть интерактивный PTY-терминал"),
                )
                .clicked()
        {
            let outcome=self.proot_config().and_then(|cfg|{
                let command=cfg.prepare([
                    "/usr/bin/env","-i",
                    "PATH=/opt/gradle/gradle-8.14.3/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
                    "HOME=/root","LANG=C.UTF-8","TERM=xterm-256color",
                    "USER=root","/bin/bash","-i"
                ],None).map_err(|e|e.to_string())?;
                apkforge_runtime::TerminalSession::start(command)
                    .map_err(|e|e.to_string())
            });
            match outcome {
                Ok(session) => {
                    self.terminal = Some(session);
                    self.terminal_status = "PTY запущен, Debian ARM64".into();
                    self.terminal_screen.clear();
                }
                Err(e) => self.terminal_status = format!("Не удалось запустить PTY: {e}"),
            }
        }
        let mut stop_terminal = false;
        if let Some(session) = &self.terminal {
            for _ in 0..8 {
                match session.try_event() {
                    Some(apkforge_runtime::TerminalEvent::Screen(content)) => {
                        self.terminal_screen = content;
                    }
                    Some(apkforge_runtime::TerminalEvent::Exited(code)) => {
                        self.terminal_status = format!("Терминал завершился с кодом {code:?}");
                        stop_terminal = true;
                        break;
                    }
                    Some(apkforge_runtime::TerminalEvent::Error(error)) => {
                        self.terminal_status = format!("PTY: {error}");
                    }
                    None => break,
                }
            }
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    ui.label(egui::RichText::new(&self.terminal_screen).monospace());
                });
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.terminal_command)
                        .hint_text("Команда Debian (выполняется от UID APKForge)"),
                );
                if ui.button("Отправить").clicked() {
                    let text = self.terminal_command.clone();
                    match session.send_line(&text) {
                        Ok(()) => self.terminal_command.clear(),
                        Err(error) => self.terminal_status = format!("PTY: {error}"),
                    }
                }
                if ui.button("Ctrl+C").clicked() {
                    if let Err(error) = session.send_interrupt() {
                        self.terminal_status = format!("PTY: {error}");
                    }
                }
                if ui.button("Закрыть терминал").clicked() {
                    stop_terminal = true;
                }
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if stop_terminal {
            self.terminal = None;
        }
        if !self.terminal_status.is_empty() {
            ui.small(&self.terminal_status);
        }
        #[cfg(target_os = "android")]
        if ui
            .add_enabled(ready, egui::Button::new("Проверить запуск Debian"))
            .clicked()
        {
            let native = self
                .android_app
                .as_ref()
                .ok_or("Android Activity missing")
                .and_then(|a| {
                    android_proot::native_libraries(a)
                        .map_err(|_| "Не удалось определить каталог нативных библиотек")
                });
            match native {
                Err(err) => self.linux_status = err.into(),
                Ok(native) => {
                    let config = apkforge_runtime::PRootConfig {
                        rootfs: root,
                        proot_executable: native.join("libapkproot.so"),
                        loader_library: native.join("libapkprootloader.so"),
                        native_library_dir: native,
                        runtime_dir: files.join("arm64-linux"),
                        cache_dir: files
                            .parent()
                            .map(|p| p.join("cache"))
                            .unwrap_or_else(|| files.join("cache")),
                        app_files_dir: files,
                    };
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let result = config.probe_guest_execution();
                        let message = match result {
                            Ok(()) => "Debian запускает программы".to_owned(),
                            Err(error) => error.to_string(),
                        };
                        let _ = tx.send(message);
                    });
                    self.linux_result = Some(rx);
                    self.linux_status = "Проверка PRoot выполняется...".into();
                }
            }
        }
        if let Some(rx) = &self.linux_result {
            match rx.try_recv() {
                Ok(result) => {
                    self.linux_status = result;
                    self.linux_result = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.linux_status = "Проверка PRoot прервана".into();
                    self.linux_result = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(160));
                }
            }
        }
        ui.small(&self.linux_status);
    }

    fn private_files_path(&self) -> PathBuf {
        #[cfg(feature = "native-html-build")]
        {
            self.private_root
                .parent()
                .unwrap_or(&self.private_root)
                .to_path_buf()
        }
        #[cfg(not(feature = "native-html-build"))]
        {
            // Store root has same standard layout (files/apkforge) but private
            // fields are feature-gated; below accessor is added to core.
            self.store
                .as_ref()
                .map(|s| {
                    s.workspace_root()
                        .parent()
                        .unwrap_or(s.workspace_root())
                        .to_path_buf()
                })
                .unwrap_or_default()
        }
    }

    fn render_history(&mut self, ui: &mut egui::Ui) {
        ui.heading("История проекта");
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            ui.label("Выбери проект, чтобы увидеть историю.");
            return;
        };
        if !project.legacy {
            design::section(ui, &project.name);
            design::hint(
                ui,
                "При восстановлении снимка создаётся отдельная копия проекта.",
            );
            let project_id = project.id.clone();
            let snapshots = store.native_snapshots(&project_id);
            if design::action(ui, "Создать снимок", true).clicked() {
                if self.dirty {
                    self.status =
                        "Сначала сохрани изменения редактора, затем создай снимок.".into();
                } else {
                    match self
                        .store
                        .as_ref()
                        .unwrap()
                        .snapshot_native(&project_id, "Резервная версия")
                    {
                        Ok(snapshot) => self.status = format!("Снимок сохранён: {}", snapshot.id),
                        Err(error) => self.status = format!("Ошибка снимка: {error}"),
                    }
                }
            }
            let mut restored = None;
            match snapshots {
                Ok(snapshots) if snapshots.is_empty() => {
                    ui.label("Снимков ещё нет.");
                }
                Ok(snapshots) => {
                    for snapshot in snapshots.into_iter().rev() {
                        ui.group(|ui| {
                            ui.strong(&snapshot.label);
                            ui.small(format!(
                                "{} файлов · {} байт · {}",
                                snapshot.file_count, snapshot.bytes, snapshot.id
                            ));
                            if ui.button("Восстановить как отдельный проект").clicked()
                            {
                                restored = Some(snapshot.id.clone());
                            }
                        });
                    }
                }
                Err(error) => {
                    ui.colored_label(egui::Color32::LIGHT_RED, format!("Ошибка истории: {error}"));
                }
            }
            if let Some(snapshot_id) = restored {
                if self.dirty {
                    self.status = "Сохрани текущие изменения перед переключением проекта.".into();
                } else {
                    match self
                        .store
                        .as_ref()
                        .unwrap()
                        .restore_native_snapshot_as_copy(&project_id, &snapshot_id)
                    {
                        Ok(restored) => {
                            self.open_project(restored);
                            self.status =
                                "Снимок восстановлен в новый проект. Оригинал сохранён.".into();
                        }
                        Err(error) => self.status = format!("Ошибка восстановления: {error}"),
                    }
                }
            }
            return;
        }
        let origin = match store.imported_legacy_id(&project.id) {
            Ok(Some(id)) => id,
            Ok(None) => {
                ui.label("Снимки нового проекта пока не реализованы.");
                return;
            }
            Err(e) => {
                ui.label(format!("Ошибка определения истории: {e}"));
                return;
            }
        };
        ui.colored_label(
            egui::Color32::YELLOW,
            "Снимки из APKForge v1.8.0 — только просмотр метаданных. Восстановление отключено.",
        );
        let mut restore_legacy = None;
        match store.legacy_versions(&origin) {
            Ok(revisions) if revisions.is_empty() => {
                ui.label("Для этого проекта пока нет сохранённых версий.");
            }
            Ok(revisions) => {
                for rev in revisions.iter().rev() {
                    ui.group(|ui| {
                        ui.strong(&rev.label);
                        ui.small(format!(
                            "{} · {} файлов · {} байт · {}",
                            rev.id, rev.files, rev.bytes, rev.timestamp
                        ));
                        if ui
                            .button("Восстановить историческую версию как копию")
                            .clicked()
                        {
                            restore_legacy = Some(rev.id.clone());
                        }
                    });
                }
            }
            Err(error) => {
                ui.colored_label(
                    egui::Color32::LIGHT_RED,
                    format!("Ошибка чтения истории: {error}"),
                );
            }
        }
        if let Some(revision) = restore_legacy {
            if self.dirty {
                self.status = "Сохрани текущие изменения перед восстановлением.".into();
            } else {
                let result = self
                    .store
                    .as_ref()
                    .unwrap()
                    .restore_legacy_snapshot_as_copy(&origin, &revision);
                match result {
                    Ok(copy) => {
                        self.open_project(copy);
                        self.status="Историческая версия восстановлена в отдельный проект. Оригинал не изменён.".into();
                    }
                    Err(error) => self.status = format!("Не удалось восстановить историю: {error}"),
                }
            }
        }
    }

    #[cfg(feature = "qwen-agent")]
    fn render_qwen_agent(&mut self, ui: &mut egui::Ui) {
        ui.strong("Qwen Code · защищённый HTTPS Bridge");
        ui.label("Официальный Qwen CLI запускается на твоём Linux-хосте, а не на телефоне.");
        ui.small("URL и токен остаются только в оперативной памяти APKForge: не записываются в проекты или Git.");
        ui.horizontal_wrapped(|ui| {
            ui.label("HTTPS-мост:");
            ui.add(
                egui::TextEdit::singleline(&mut self.qwen_bridge_url)
                    .hint_text("https://bridge.example.org")
                    .desired_width(250.0),
            );
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Токен моста:");
            ui.add(
                egui::TextEdit::singleline(&mut self.qwen_bridge_token)
                    .password(true)
                    .hint_text("Секретный Bearer-токен"),
            );
        });
        let selected = self
            .project
            .as_ref()
            .filter(|p| !p.legacy && p.kind == ProjectKind::Html)
            .map(|p| p.id.clone());
        if let Some(id) = &selected {
            if let Some(store) = &self.store {
                if let Ok(messages) = store.native_chat(id, "qwen") {
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .show(ui, |ui| {
                            for entry in messages.iter().rev().take(12).rev() {
                                ui.group(|ui| {
                                    ui.strong(match entry.role.as_str() {
                                        "user" => "Ты",
                                        "assistant" => "Qwen Code",
                                        _ => "Ошибка",
                                    });
                                    ui.label(&entry.text);
                                });
                            }
                        });
                }
            }
            ui.label("Задача для Qwen Code:");
            ui.add(
                egui::TextEdit::multiline(&mut self.qwen_prompt)
                    .desired_rows(3)
                    .hint_text("Измени существующий HTML-проект..."),
            );
        } else {
            ui.label("Выбери и открой редактируемый HTML-проект.");
        }
        let enabled = selected.is_some() && !self.qwen_busy && !self.dirty;
        if ui
            .add_enabled(
                enabled,
                egui::Button::new("Подтвердить и запустить Qwen Code"),
            )
            .clicked()
        {
            let url = self.qwen_bridge_url.clone();
            let token = self.qwen_bridge_token.clone();
            let task = self.qwen_prompt.trim().to_owned();
            let store = self.store.as_ref().unwrap().clone();
            let id = selected.unwrap();
            // Check validation before launching a background task.
            match apkforge_agent::QwenBridge::new(&url, &token) {
                Err(error) => self.status = format!("Qwen: {error}"),
                Ok(_) => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let outcome = (|| -> Result<apkforge_agent::RunReport, String> {
                            let bridge = apkforge_agent::QwenBridge::new(&url, &token)
                                .map_err(|e| e.to_string())?;
                            let recent = store
                                .native_chat(&id, "qwen")
                                .map_err(|e| e.to_string())?
                                .into_iter()
                                .map(|m| apkforge_agent::ChatSummary {
                                    role: m.role,
                                    content: m.text,
                                })
                                .collect::<Vec<_>>();
                            store
                                .append_native_chat(&id, "qwen", "user", &task)
                                .map_err(|e| e.to_string())?;
                            let result = bridge
                                .run_approved(&store, &id, &task, &recent, true)
                                .map_err(|e| e.to_string())?;
                            store
                                .append_native_chat(&id, "qwen", "assistant", &result.summary)
                                .map_err(|e| e.to_string())?;
                            Ok(result)
                        })();
                        let changed = outcome.is_ok();
                        let status = match outcome {
                            Ok(ok) => {
                                format!("Qwen: {} (изменено файлов: {})", ok.summary, ok.file_count)
                            }
                            Err(error) => {
                                let safe = error.chars().take(500).collect::<String>();
                                let _ = store.append_native_chat(&id, "qwen", "error", &safe);
                                format!("Qwen: {safe}")
                            }
                        };
                        let _ = tx.send((id, status, changed));
                    });
                    self.qwen_result = Some(rx);
                    self.qwen_busy = true;
                    self.status = "Qwen Code выполняет задачу на HTTPS-мосте...".into();
                    self.qwen_prompt.clear();
                }
            }
        }
        if self.qwen_busy {
            ui.small("Выполняется запрос. Не редактируй проект до завершения.");
            if let Some(rx) = &self.qwen_result {
                match rx.try_recv() {
                    Ok((id, status, changed)) => {
                        self.status = status;
                        self.qwen_busy = false;
                        self.qwen_result = None;
                        if changed
                            && self.project.as_ref().map(|p| p.id.as_str()) == Some(id.as_str())
                        {
                            self.load_file();
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.qwen_busy = false;
                        self.qwen_result = None;
                        self.status = "Qwen: выполнение прервано".into();
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(300));
                    }
                }
            }
        }
    }

    #[cfg(target_os = "android")]
    fn launch_local_agent_cli(&mut self, kind: &str) {
        if self.terminal.is_some() {
            self.status = "Сначала закрой существующий PTY-терминал".into();
            return;
        }
        if self.toolchain_job.is_some() {
            self.status = "Дождись окончания установки инструментов".into();
            return;
        }
        if self.dirty {
            self.status = "Сначала сохрани изменения файла, затем запусти агента".into();
            return;
        }
        let guest_bin = match kind {
            "codex" => "/opt/node-v22/bin/codex",
            "qwen" => "/opt/node-v22/bin/qwen",
            _ => {
                self.status = "Неподдерживаемый агент".into();
                return;
            }
        };
        let files = self.private_files_path();
        if std::fs::symlink_metadata(
            files
                .join("arm64-linux/rootfs")
                .join(guest_bin.trim_start_matches('/')),
        )
        .is_err()
        {
            self.status = format!("{kind} CLI ещё не установлен. Установи его во вкладке Linux.");
            return;
        }
        let workspace = self.project.as_ref().filter(|p| !p.legacy).and_then(|p| {
            self.store
                .as_ref()
                .map(|s| s.workspace_root().join("projects").join(&p.id))
        });
        if let (Some(project), Some(store)) = (&self.project, &self.store) {
            if !project.legacy {
                let label = format!("Перед запуском {} CLI", kind);
                if let Err(error) = store.snapshot_native(&project.id, &label) {
                    self.status = format!("Снимок перед агентом не создан: {error}");
                    return;
                }
            }
        }
        let result = self.proot_config().and_then(|cfg| {
            let args = [
                "/usr/bin/env",
                "-i",
                "HOME=/root",
                "LANG=C.UTF-8",
                "TERM=xterm-256color",
                "USER=root",
                "PATH=/opt/node-v22/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
                guest_bin,
            ];
            let command = cfg
                .prepare(args, workspace.as_deref())
                .map_err(|error| error.to_string())?;
            apkforge_runtime::TerminalSession::start(command).map_err(|error| error.to_string())
        });
        match result {
            Ok(pty) => {
                self.preview = None;
                self.terminal = Some(pty);
                self.terminal_screen.clear();
                self.terminal_status = format!(
                    "{} CLI запущен в Debian ARM64; вход выполняется через официальный CLI.",
                    kind
                );
                self.tab = Tab::Linux;
                self.status = format!("{} CLI открыт в интерактивном Rust PTY.", kind);
            }
            Err(error) => self.status = format!("{} CLI не запустился: {error}", kind),
        }
    }

    fn render_agents(&mut self, ui: &mut egui::Ui) {
        ui.heading("Агенты");
        design::section(ui, "Codex и Qwen Code");
        design::hint(ui, "Вход через официальный CLI в Debian ARM64.");
        ui.small("Агенты работают в PRoot под UID APKForge, поэтому могут изменять локальные файлы. Перед запуском создаётся снимок проекта.");
        #[cfg(target_os = "android")]
        {
            let mut requested = None;
            ui.horizontal_wrapped(|ui| {
                if ui.button("Запустить Codex CLI").clicked() {
                    requested = Some("codex");
                }
                if ui.button("Запустить Qwen Code CLI").clicked() {
                    requested = Some("qwen");
                }
            });
            if let Some(provider) = requested {
                self.launch_local_agent_cli(provider);
            }
        }
        #[cfg(not(target_os = "android"))]
        ui.small("Локальные CLI доступны только в Android-версии.");
        ui.separator();
        #[cfg(feature = "qwen-agent")]
        self.render_qwen_agent(ui);
        #[cfg(not(feature = "qwen-agent"))]
        ui.label("Qwen Code Bridge отключён в этой сборке Rust.");
        ui.label("ChatGPT/Codex OAuth пока не перенесён; доступный Qwen Bridge работает через официальный Qwen CLI на Linux-хосте.");
        let (Some(store), Some(project)) = (&self.store, &self.project) else {
            ui.label("Выбери проект, чтобы просмотреть историю переписок.");
            return;
        };
        let origin = match store.imported_legacy_id(&project.id) {
            Ok(Some(id)) => id,
            Ok(None) => {
                ui.label("История переписок нового проекта отсутствует.");
                return;
            }
            Err(e) => {
                ui.label(format!("Ошибка определения переписки: {e}"));
                return;
            }
        };
        ui.separator();
        ui.strong("Историческая переписка v1.8.0 (только чтение)");
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(self.chat_provider == "chatgpt", "ChatGPT")
                .clicked()
            {
                self.chat_provider = "chatgpt";
            }
            if ui
                .selectable_label(self.chat_provider == "qwen", "Qwen")
                .clicked()
            {
                self.chat_provider = "qwen";
            }
        });
        match store.legacy_chat(&origin, self.chat_provider) {
            Ok(Some(chat)) => {
                if chat.can_continue {
                    ui.label("Сохранён контекст агентной переписки, но отправка сообщений пока отключена.");
                }
                for message in chat.messages {
                    ui.group(|ui| {
                        ui.strong(message.role);
                        ui.label(message.text);
                    });
                }
            }
            Ok(None) => {
                ui.label("История выбранного агента в этом проекте отсутствует.");
            }
            Err(error) => {
                ui.colored_label(
                    egui::Color32::LIGHT_RED,
                    format!("Ошибка чтения переписки: {error}"),
                );
            }
        }
    }
}

impl eframe::App for ForgeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(all(target_os = "android", feature = "native-html-build"))]
        if let Some(receiver) = &self.imported_asset {
            match receiver.try_recv() {
                Ok(Ok(Some(android_import::ImportedAsset::SourceProject(project)))) => {
                    self.imported_asset = None;
                    self.open_project(project);
                    self.status = "Архив импортирован как новый проект".into();
                }
                Ok(Ok(Some(android_import::ImportedAsset::DebianInstalled(report)))) => {
                    self.imported_asset = None;
                    self.status = format!(
                        "Debian ARM64 установлен: {} записей, {} байт",
                        report.files, report.expanded
                    );
                    self.tab = Tab::Linux;
                }
                Ok(Ok(None)) => {
                    self.imported_asset = None;
                }
                Ok(Err(error)) => {
                    self.imported_asset = None;
                    self.status = format!("Не удалось обработать переданный архив: {error}");
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.imported_asset = None;
                    self.status = "Операция импорта была прервана".into();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(250));
                }
            }
        }
        #[cfg(all(target_os = "android", feature = "native-html-build"))]
        if let Some(rx) = &self.native_build {
            match rx.try_recv() {
                Ok((id, result)) => {
                    self.native_build = None;
                    let active = self.project.as_ref().is_some_and(|p| p.id == id);
                    match result {
                        Ok(path) => {
                            if active {
                                self.generated_apk = Some(path.clone());
                            }
                            self.status = "Rust APK готов к экспорту.".into();
                        }
                        Err(err) => self.status = format!("Сборка Rust APK: {err}"),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.native_build = None;
                    self.status = "Сборка Rust прервана.".into();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(250));
                }
            }
        }
        #[cfg(target_os = "android")]
        let mut content = {
            let mut bounds = ui.available_rect_before_wrap();
            let size = bounds.size();
            let scale = ui.ctx().pixels_per_point();
            if let Some(app) = &self.android_app
                && self.window_insets.map(|(old, _)| old) != Some(size)
            {
                let pixels = android_insets::read(app).unwrap_or_else(|err| {
                    log::warn!("Could not read Android window insets: {err}");
                    [0, (32.0 * scale) as i32, 0, (48.0 * scale) as i32]
                });
                self.window_insets = Some((size, pixels));
            }
            if let Some((_, pixels)) = self.window_insets {
                let [left, top, right, bottom] = pixels.map(|px| px as f32 / scale);
                bounds.min += egui::vec2(left, top);
                let now = ui.ctx().input(|i| i.time);
                if ui.memory(|m| m.focused().is_some()) || self.ime.0 > 0 {
                    if now >= self.ime.1 {
                        self.ime.0 = self
                            .android_app
                            .as_ref()
                            .and_then(|app| android_insets::keyboard(app).ok())
                            .unwrap_or(0);
                        self.ime.1 = now + 0.15;
                    }
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(160));
                }
                let keyboard = self.ime.0 as f32 / scale;
                bounds.max -= egui::vec2(right, bottom.max(keyboard.min((size.y - 180.).max(0.))));
            }

            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
            child.shrink_clip_rect(bounds);
            child
        };
        #[cfg(target_os = "android")]
        let ui = &mut content;
        design::style(ui);
        let rect = ui.available_rect_before_wrap();
        ui.painter()
            .rect_filled(ui.ctx().viewport_rect(), 0, design::BG);
        let compact = rect.height() < 450.;
        let top = if compact { 0. } else { 56. };
        let bottom = if compact { 55. } else { 65. };
        if !compact {
            design::header(
                ui,
                egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), top)),
            );
        }
        let mut nav = rect;
        nav.min.y = rect.bottom() - bottom;
        let mut main = rect.shrink2(egui::vec2(15., 0.));
        main.min.y += top + 5.;
        main.max.y = nav.top() - 5.;
        if main.height() > 0. {
            let mut body = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(main)
                    .id_salt(("screen", self.tab as u8)),
            );
            body.shrink_clip_rect(main);
            egui::ScrollArea::vertical()
                .id_salt("page")
                .auto_shrink([false, false])
                .show(&mut body, |ui| {
                    ui.set_min_width(ui.available_width());
                    match self.tab {
                        Tab::Projects => self.render_projects(ui),
                        Tab::Editor => self.render_editor(ui),
                        Tab::History => self.render_history(ui),
                        Tab::Build => self.render_build(ui),
                        Tab::Agents => self.render_agents(ui),
                        Tab::Linux => self.render_linux(ui),
                    }
                    if !self.status.is_empty() {
                        ui.add_space(4.);
                        design::hint(ui, &self.status);
                    }
                    ui.add_space(12.);
                });
        }
        design::navigation(ui, nav, &mut self.tab);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    let root = app
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("apkforge"); // Legacy sibling: ../apkforge-projects (read-only)
    #[cfg(feature = "native-html-build")]
    let shared_import = {
        let (sender, receiver) = std::sync::mpsc::channel();
        let import_app = app.clone();
        let import_root = root.clone();
        std::thread::spawn(move || {
            let result = android_import::import_initial_shared_asset(&import_app, &import_root)
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
        });
        receiver
    };
    let activity = app.clone();
    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };
    if let Err(error) = eframe::run_native(
        "APKForge Native",
        options,
        Box::new(move |cc| {
            design::fonts(&cc.egui_ctx);
            #[allow(unused_mut)]
            let mut app = ForgeApp::new(root.clone());
            app.android_app = Some(activity.clone());
            #[cfg(feature = "native-html-build")]
            {
                app.imported_asset = Some(shared_import);
            }
            Ok(Box::new(app))
        }),
    ) {
        log::error!("APKForge Native error: {error}");
    }
}
