//! NativeActivity does not forward IME composition through its text input API.
//! Open an Android EditText on the UI thread for real keyboard composition,
//! selection and dictation. Dismissal can only change an in-memory draft.
use super::egui;
#[derive(Clone, Copy)]
pub(super) enum Kind {
    Line,
    Multiline,
    Code,
    Password,
}

pub(super) fn line(
    ui: &mut egui::Ui,
    value: &mut String,
    title: &str,
    hint: &str,
    limit: usize,
) -> egui::Response {
    let field = ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .char_limit(limit)
            .desired_width(f32::INFINITY),
    );
    edit(ui, field, value, title, Kind::Line, limit)
}
#[cfg(not(target_os = "android"))]
pub(super) fn edit(
    _: &mut egui::Ui,
    field: egui::Response,
    _: &mut String,
    _: &str,
    _: Kind,
    _: usize,
) -> egui::Response {
    field
}

#[cfg(target_os = "android")]
pub(super) use android::{bind, edit};
#[cfg(target_os = "android")]
mod android {
    use super::{Kind, egui};
    use apkforge_core::content_hash;
    use jni::{
        JValue, JavaVM, jni_sig, jni_str,
        objects::{JObject, JString},
        refs::Global,
    };
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };
    use winit::platform::android::activity::AndroidApp;
    use zeroize::{Zeroize, Zeroizing};

    type Result<T> = jni::errors::Result<T>;
    struct Window {
        dialog: Global<JObject<'static>>,
        input: Global<JObject<'static>>,
    }
    enum State {
        Calling,
        Showing(Window),
        Done(Zeroizing<String>),
        Failed,
        Rejected,
    }
    struct Pending {
        target: egui::Id,
        original: String,
        next_poll: f64,
        completed: Option<f64>,
        state: State,
    }
    #[derive(Clone)]
    struct Bridge {
        app: AndroidApp,
        pending: Arc<Mutex<Option<Pending>>>,
    }
    fn bridge(ctx: &egui::Context) -> Option<Bridge> {
        ctx.data(|data| data.get_temp(egui::Id::unique("system-input")))
    }

    fn show(app: &AndroidApp, title: &str, initial: &str, kind: Kind) -> Result<Window> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        let raw = app.activity_as_ptr() as jni::sys::jobject;
        vm.attach_current_thread(|env|->Result<Window>{
            let activity=unsafe{env.as_cast_raw::<Global<JObject>>(&raw)?};
            let input=env.new_object(jni_str!("android/widget/EditText"),jni_sig!("(Landroid/content/Context;)V"),&[JValue::Object(&activity)])?;
            let multiline=matches!(kind,Kind::Multiline|Kind::Code);
            let secret=matches!(kind,Kind::Password);
            // TYPE_CLASS_TEXT, MULTI_LINE, TEXT_VARIATION_PASSWORD and NO_SUGGESTIONS.
            let input_type=match kind{Kind::Password=>0x80081, Kind::Line=>0x80001, Kind::Code=>0xa0001, Kind::Multiline=>0x20001};
            env.call_method(&input,jni_str!("setInputType"),jni_sig!("(I)V"),&[JValue::Int(input_type)])?;
            env.call_method(&input,jni_str!("setImeOptions"),jni_sig!("(I)V"),&[JValue::Int(0x03000000)])?;
            env.call_method(&input,jni_str!("setSaveEnabled"),jni_sig!("(Z)V"),&[JValue::Bool(false)])?;
            env.call_method(&input,jni_str!("setImportantForAutofill"),jni_sig!("(I)V"),&[JValue::Int(2)])?;
            env.call_method(&input,jni_str!("setMaxLines"),jni_sig!("(I)V"),&[JValue::Int(if multiline{12}else{1})])?;
            if multiline{
                env.call_method(&input,jni_str!("setMinLines"),jni_sig!("(I)V"),&[JValue::Int(4)])?;
                env.call_method(&input,jni_str!("setGravity"),jni_sig!("(I)V"),&[JValue::Int(0x00800033)])?;
            }
            if matches!(kind,Kind::Code){
                let mono=env.get_static_field(jni_str!("android/graphics/Typeface"),jni_str!("MONOSPACE"),jni_sig!("Landroid/graphics/Typeface;"))?.l()?;
                env.call_method(&input,jni_str!("setTypeface"),jni_sig!("(Landroid/graphics/Typeface;)V"),&[JValue::Object(&mono)])?;
                env.call_method(&input,jni_str!("setTextSize"),jni_sig!("(F)V"),&[JValue::Float(14.)])?;
            }
            let text=env.new_string(initial)?;
            env.call_method(&input,jni_str!("setText"),jni_sig!("(Ljava/lang/CharSequence;)V"),&[JValue::Object(&text)])?;
            env.call_method(&input,jni_str!("setSelection"),jni_sig!("(I)V"),&[JValue::Int(if matches!(kind,Kind::Code){0}else{initial.encode_utf16().count() as i32})])?;
            let builder=env.new_object(jni_str!("android/app/AlertDialog$Builder"),jni_sig!("(Landroid/content/Context;)V"),&[JValue::Object(&activity)])?;
            let label=env.new_string(title)?;
            env.call_method(&builder,jni_str!("setTitle"),jni_sig!("(Ljava/lang/CharSequence;)Landroid/app/AlertDialog$Builder;"),&[JValue::Object(&label)])?;
            env.call_method(&builder,jni_str!("setView"),jni_sig!("(Landroid/view/View;)Landroid/app/AlertDialog$Builder;"),&[JValue::Object(&input)])?;
            let done=env.new_string("Готово")?;
            env.call_method(&builder,jni_str!("setPositiveButton"),jni_sig!("(Ljava/lang/CharSequence;Landroid/content/DialogInterface$OnClickListener;)Landroid/app/AlertDialog$Builder;"),&[JValue::Object(&done),JValue::Object(&JObject::null())])?;
            let dialog=env.call_method(&builder,jni_str!("create"),jni_sig!("()Landroid/app/AlertDialog;"),&[])?.l()?;
            env.call_method(&dialog,jni_str!("setCanceledOnTouchOutside"),jni_sig!("(Z)V"),&[JValue::Bool(false)])?;
            let window=env.call_method(&dialog,jni_str!("getWindow"),jni_sig!("()Landroid/view/Window;"),&[])?.l()?;
            if !window.is_null(){
                // ADJUST_RESIZE | STATE_ALWAYS_VISIBLE.
                env.call_method(&window,jni_str!("setSoftInputMode"),jni_sig!("(I)V"),&[JValue::Int(0x15)])?;
                if secret {env.call_method(&window,jni_str!("addFlags"),jni_sig!("(I)V"),&[JValue::Int(0x2000)])?;}
            }
            env.call_method(&input,jni_str!("requestFocus"),jni_sig!("()Z"),&[])?;
            let retained=Window{dialog:env.new_global_ref(&dialog)?,input:env.new_global_ref(&input)?};
            env.call_method(&dialog,jni_str!("show"),jni_sig!("()V"),&[])?;
            Ok(retained)
        })
    }
    fn check(app: &AndroidApp, window: Window) -> Result<State> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> Result<State> {
            if env
                .call_method(&window.dialog, jni_str!("isShowing"), jni_sig!("()Z"), &[])?
                .z()?
            {
                return Ok(State::Showing(window));
            }
            let value = env
                .call_method(
                    &window.input,
                    jni_str!("getText"),
                    jni_sig!("()Landroid/text/Editable;"),
                    &[],
                )?
                .l()?;
            let text = env
                .call_method(
                    &value,
                    jni_str!("toString"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            let result = unsafe { JString::from_raw(env, text.into_raw() as jni::sys::jstring) };
            Ok(State::Done(Zeroizing::new(result.try_to_string(env)?)))
        })
    }
    impl Bridge {
        fn dispatch(
            &self,
            ctx: &egui::Context,
            job: impl FnOnce(&AndroidApp) -> Result<State> + Send + 'static,
        ) {
            let state = self.pending.clone();
            let app = self.app.clone();
            let context = ctx.clone();
            self.app.run_on_java_main_thread(Box::new(move || {
                let update = job(&app).unwrap_or(State::Failed);
                if let Ok(mut slot) = state.lock()
                    && let Some(task) = slot.as_mut()
                {
                    task.state = update;
                }
                context.request_repaint();
            }));
        }
    }

    pub(crate) fn bind(ctx: &egui::Context, app: &AndroidApp, status: &mut String) {
        let Some(bridge) = bridge(ctx) else {
            ctx.data_mut(|d| {
                d.insert_temp(
                    egui::Id::unique("system-input"),
                    Bridge {
                        app: app.clone(),
                        pending: Arc::new(Mutex::new(None)),
                    },
                )
            });
            return;
        };
        let now = ctx.input(|i| i.time);
        let Ok(mut slot) = bridge.pending.lock() else {
            return;
        };
        let Some(task) = slot.as_mut() else { return };
        match &task.state {
            State::Rejected => {
                *status =
                    "Проверь длину текста и переносы строк. Исходное значение сохранено.".into();
                *slot = None;
            }
            State::Failed => {
                *status =
                    "Не удалось открыть клавиатуру Android. Можно вставить текст из буфера обмена."
                        .into();
                *slot = None;
            }
            State::Calling => {}
            State::Showing(_) => {
                if now >= task.next_poll {
                    let State::Showing(window) = std::mem::replace(&mut task.state, State::Calling)
                    else {
                        return;
                    };
                    task.next_poll = now + 0.20;
                    drop(slot);
                    bridge.dispatch(ctx, move |app| check(app, window));
                }
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            State::Done(_) => {
                // If the original field was removed during the dialog's
                // lifetime, never insert its text into a different view.
                if now > *task.completed.get_or_insert(now) + 4. {
                    *slot = None;
                }
            }
        }
    }

    pub(crate) fn edit(
        ui: &mut egui::Ui,
        mut field: egui::Response,
        value: &mut String,
        title: &str,
        kind: Kind,
        limit: usize,
    ) -> egui::Response {
        let Some(bridge) = bridge(ui.ctx()) else {
            return field;
        };
        let id = field.id.with(title);
        let Ok(mut slot) = bridge.pending.lock() else {
            return field;
        };
        if let Some(task) = slot.as_ref() {
            if task.target == id
                && let State::Done(text) = &task.state
            {
                if task.original == content_hash(value.as_bytes())
                    && !text.contains('\0')
                    && text.chars().count() <= limit
                    && (!matches!(kind, Kind::Password | Kind::Line)
                        || !text.contains(['\r', '\n']))
                    && **text != *value
                {
                    value.zeroize();
                    value.push_str(text);
                    field.mark_changed();
                } else if **text != *value {
                    if let Some(p) = slot.as_mut() {
                        p.state = State::Rejected;
                    }
                    return field;
                }
                *slot = None;
                field.surrender_focus();
            }
            return field;
        }
        let shortcut = field.has_focus()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F2));
        let touch = field.clicked()
            && (matches!(kind, Kind::Code) || ui.input(|i| i.pointer.any_released()));
        if (shortcut || touch) && field.enabled() {
            let title = title.to_owned();
            let initial = Zeroizing::new(value.clone());
            *slot = Some(Pending {
                state: State::Calling,
                target: id,
                original: content_hash(value.as_bytes()),
                next_poll: 0.,
                completed: None,
            });
            drop(slot);
            field.surrender_focus();
            bridge.dispatch(ui.ctx(), move |app| {
                show(app, &title, &initial, kind).map(State::Showing)
            });
        }
        field
    }
}
