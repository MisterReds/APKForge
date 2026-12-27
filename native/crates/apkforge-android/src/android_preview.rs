//! Open system Android browser for ephemeral native Rust localhost preview.
//! No Java/Kotlin application source or embedded WebView.
use jni::{JValue, JavaVM, jni_sig, jni_str, objects::JObject, refs::Global};
use std::error::Error;
use winit::platform::android::activity::AndroidApp;

pub fn open_browser(app: &AndroidApp, url: &str) -> Result<(), Box<dyn Error>> {
    if !url.starts_with("http://127.0.0.1:") || !url.contains("/t/") || url.len() > 150 {
        return Err("Only APKForge localhost preview URLs are allowed".into());
    }
    launch(app, url)
}
pub fn open_github(app: &AndroidApp, url: &str) -> Result<(), Box<dyn Error>> {
    if !url.starts_with("https://github.com/") {
        return Err("Invalid GitHub URL".into());
    }
    launch(app, url)
}
fn launch(app: &AndroidApp, url: &str) -> Result<(), Box<dyn Error>> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw = app.activity_as_ptr() as jni::sys::jobject;
    vm.attach_current_thread(|env| -> Result<(), Box<dyn Error>> {
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let action = env.new_string("android.intent.action.VIEW")?;
        let uri_string = env.new_string(url)?;
        let uri = env
            .call_static_method(
                jni_str!("android/net/Uri"),
                jni_str!("parse"),
                jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                &[JValue::Object(&uri_string)],
            )?
            .l()?;
        let intent = env.new_object(
            jni_str!("android/content/Intent"),
            jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
            &[JValue::Object(&action), JValue::Object(&uri)],
        )?;
        env.call_method(
            &activity,
            jni_str!("startActivity"),
            jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    })
}
pub fn open_supported_regions(app: &AndroidApp) -> Result<(), Box<dyn Error>> {
    launch(
        app,
        "https://help.openai.com/en/articles/7947663-chatgpt-and-openai-api-supported-countries-and-territories",
    )
}

pub fn open_device(app: &AndroidApp) -> Result<(), Box<dyn Error>> {
    launch(app, "https://auth.openai.com/codex/device")
}

pub fn open_authorize(app: &AndroidApp, url: &str) -> Result<(), Box<dyn Error>> {
    if !apkforge_runtime::account::valid_browser_url(url) {
        return Err("Недопустимая ссылка для авторизации".into());
    }
    launch(app, url)
}
