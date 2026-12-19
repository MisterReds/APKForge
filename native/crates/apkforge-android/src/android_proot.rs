//! Locate the app's Android native-library directory using framework JNI.
//! All own application sources here are Rust. Android still has Java framework.
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JObject, JString},
    refs::Global,
};
use std::{error::Error, path::PathBuf};
use winit::platform::android::activity::AndroidApp;

pub fn native_libraries(app: &AndroidApp) -> Result<PathBuf, Box<dyn Error>> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw = app.activity_as_ptr() as jni::sys::jobject;
    vm.attach_current_thread(|env| -> Result<PathBuf, Box<dyn Error>> {
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let info = env
            .call_method(
                &activity,
                jni_str!("getApplicationInfo"),
                jni_sig!("()Landroid/content/pm/ApplicationInfo;"),
                &[],
            )?
            .l()?;
        let java_path = env
            .get_field(
                &info,
                jni_str!("nativeLibraryDir"),
                jni_sig!("Ljava/lang/String;"),
            )?
            .l()?;
        if java_path.is_null() {
            return Err("No Android nativeLibraryDir".into());
        }
        // Transfer ownership of a temporary JNI local reference to JString.
        let java_path =
            unsafe { JString::from_raw(env, java_path.into_raw() as jni::sys::jstring) };
        let path = PathBuf::from(java_path.try_to_string(env)?);
        if !path.is_absolute() {
            return Err("Native library path is not absolute".into());
        }
        Ok(path)
    })
}
