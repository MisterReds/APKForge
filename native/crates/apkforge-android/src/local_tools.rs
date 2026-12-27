use super::{ForgeApp, android_proot, design, egui};
use apkforge_runtime::Builtin;
use std::{
    sync::mpsc::{self, Receiver},
    time::Duration,
};
use winit::platform::android::activity::AndroidApp;

pub(super) fn bundled(app: &AndroidApp) -> Result<Builtin, String> {
    let native = android_proot::native_libraries(app).map_err(|e| e.to_string())?;
    let home = app
        .internal_data_path()
        .ok_or("Нет доступа к папке приложения.")?
        .join("built-in-tools");
    Ok(Builtin { native, home })
}
pub(super) fn unpack(app: &AndroidApp, tools: &Builtin) -> Result<(), String> {
    if tools.ready() {
        return Ok(());
    }
    let asset = app
        .asset_manager()
        .open(c"rust-arm64.tar.gz")
        .ok_or("В APK нет библиотек Rust.")?;
    tools
        .install(asset)
        .map_err(|e| format!("Подготовка библиотек Rust. {e}"))
}

#[derive(Default)]
pub(super) struct Tools {
    pub(super) secret: bool,
    pub(super) qwen_start: Option<Receiver<Result<std::process::Command, String>>>,
    receiver: Option<Receiver<(bool, String)>>,
    lines: Vec<(bool, String)>,
    script: String,
    output: String,
    quick: Option<Receiver<Result<String, String>>>,
}
impl ForgeApp {
    pub(super) fn local_tools(&mut self, ui: &mut egui::Ui) {
        let Some(app) = self.android_app.clone() else {
            return;
        };
        let model = &mut self.tools;
        if let Some(rx) = &model.receiver {
            while let Ok(update) = rx.try_recv() {
                model.lines.push(update);
            }
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Disconnected) => model.receiver = None,
                Ok(update) => model.lines.push(update),
                _ => ui.ctx().request_repaint_after(Duration::from_millis(225)),
            }
        }
        let mut open = None;
        design::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            design::section(ui, "Встроенные инструменты");
            design::hint(
                ui,
                "Rust, LLD, QuickJS и Node.js входят в APK и работают офлайн.",
            );
            for (ok, line) in &model.lines {
                ui.colored_label(
                    if *ok {
                        design::GREEN
                    } else {
                        egui::Color32::LIGHT_RED
                    },
                    line,
                );
            }
            let mut check=false;
            let mut install=false;
            if model.receiver.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Запускаю инструменты…");
                });
            }else{
                check=design::action(ui,"Проверить инструменты",false).clicked();
                install=design::action(ui,"Подготовить для терминала",false).clicked();
                design::hint(ui,"Распаковать библиотеки Rust и Qwen Code из APK. Нужны до 300 МБ свободного места.");
            }
            if check||install{
                let activity = app.clone();
                let ctx = ui.ctx().clone();
                let (tx, rx) = mpsc::channel();
                model.lines.clear();
                model.receiver = Some(rx);
                std::thread::spawn(move || {
                    let report = |ok: bool, line: String| {
                        let _ = tx.send((ok, line));
                        ctx.request_repaint();
                    };
                    let tools = match bundled(&activity) {
                        Ok(t) => t,
                        Err(e) => {
                            report(false, e);
                            return;
                        }
                    };
                    if install{
                        report(true,"Подготавливаю компилятор Rust…".into());
                        match unpack(&activity,&tools){
                            Ok(())=>report(true,"Rust · библиотеки готовы".into()),
                            Err(e)=>report(false,e)
                        }
                        report(true,"Подготавливаю Qwen Code…".into());
                        match activity.internal_data_path().ok_or_else(||"Недоступна папка приложения".to_string())
                            .and_then(|home|super::local_cli::qwen_command(&activity,&home.join("local-qwen"))){
                            Ok(_)=>report(true,"Qwen Code · файлы готовы".into()),
                            Err(e)=>report(false,e)
                        }
                    }
                    let js = tools.js("console.log(6*7)");
                    match js {
                        Ok(result) if result.trim() == "42" => {
                            report(true, "QuickJS · 6 × 7 = 42".into())
                        }
                        Ok(result) => report(false, format!("QuickJS · {result}")),
                        Err(e) => report(false, format!("QuickJS · {e}")),
                    }
                    for (label, probe) in [
                        (
                            "Node.js",
                            Builtin::node_version as fn(&Builtin) -> std::io::Result<String>,
                        ),
                        ("LLD", Builtin::linker_version),
                        ("Rust", Builtin::rust_version),
                    ] {
                        match probe(&tools) {
                            Ok(version) => {
                                report(true, version.split(" (").next().unwrap_or(&version).into())
                            }
                            Err(e) => report(false, format!("{label} · {e}")),
                        }
                    }
                    report(
                        true,
                        if tools.ready() {
                            "Библиотеки Rust распакованы".into()
                        } else {
                            "Библиотеки распакуются при первой сборке".into()
                        },
                    );
                });
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Консоль Node.js").clicked() {
                    open = Some("node");
                }
                if ui.button("Консоль QuickJS").clicked() {
                    open = Some("js");
                }
            });
            ui.collapsing("Выполнить JavaScript", |ui| {
                let input = ui.add(
                    egui::TextEdit::multiline(&mut model.script)
                        .code_editor()
                        .lock_focus(false)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text("console.log(6 * 7)"),
                );
                super::system_input::edit(
                    ui,
                    input,
                    &mut model.script,
                    "JavaScript",
                    super::system_input::Kind::Code,
                    65536,
                );
                design::hint(
                    ui,
                    "Для вывода используй console.log. Запускай только доверенный код.",
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(model.quick.is_none(), egui::Button::new("Выполнить"))
                        .clicked()
                    {
                        let script = if model.script.trim().is_empty() {
                            "console.log(6 * 7)".to_owned()
                        } else {
                            model.script.clone()
                        };
                        let ctx = ui.ctx().clone();
                        let app = app.clone();
                        let (tx, rx) = mpsc::channel();
                        model.quick = Some(rx);
                        model.output.clear();
                        std::thread::spawn(move || {
                            let result = bundled(&app)
                                .and_then(|tools| tools.js(&script).map_err(|e| e.to_string()));
                            let _ = tx.send(result);
                            ctx.request_repaint();
                        });
                    }
                });
                if let Some(rx) = &model.quick {
                    match rx.try_recv() {
                        Ok(result) => {
                            model.quick = None;
                            model.output = match result {
                                Ok(s) if s.trim().is_empty() => "Выполнено без вывода".into(),
                                Ok(s) | Err(s) => s,
                            };
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            model.quick = None;
                            model.output = "Выполнение прервано".into();
                        }
                        Err(_) => {
                            ui.spinner();
                            ui.ctx().request_repaint_after(Duration::from_millis(180));
                        }
                    }
                }
                if !model.output.is_empty() {
                    ui.monospace(&model.output);
                }
            });
        });
        if let Some(mode) = open {
            self.begin_local(mode);
        }
    }
}
