use jni::{
    JValue, JavaVM, jni_sig, jni_str,
    objects::{JObject, JString},
    refs::Global,
};
use winit::platform::android::activity::AndroidApp;
// Only read the clipboard in response to an explicit user gesture.
// Never put the credential in egui text/undo state or on disk.
pub(super) fn clipboard(
    app: &AndroidApp,
    copy: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    transfer(app, copy, false)
}
pub(super) fn copy_sensitive(
    app: &AndroidApp,
    value: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    transfer(app, Some(value), true).map(|_| ())
}
fn transfer(
    app: &AndroidApp,
    copy: Option<&str>,
    sensitive: bool,
) -> Result<String, Box<dyn std::error::Error>> {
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
            let label=env.new_string("APKForge")?;
            let text=env.new_string(value)?;
            let data=env.call_static_method(jni_str!("android/content/ClipData"),jni_str!("newPlainText"),jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),&[JValue::Object(&label),JValue::Object(&text)])?.l()?;
            if sensitive {
                let d=env.call_method(&data,jni_str!("getDescription"),jni_sig!("()Landroid/content/ClipDescription;"),&[])?.l()?;
                let extras=env.new_object(jni_str!("android/os/PersistableBundle"),jni_sig!("()V"),&[])?;
                let flag=env.new_string("android.content.extra.IS_SENSITIVE")?;
                env.call_method(&extras,jni_str!("putBoolean"),jni_sig!("(Ljava/lang/String;Z)V"),&[JValue::Object(&flag),JValue::Bool(true)])?;
                env.call_method(&d,jni_str!("setExtras"),jni_sig!("(Landroid/os/PersistableBundle;)V"),&[JValue::Object(&extras)])?;
            }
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
