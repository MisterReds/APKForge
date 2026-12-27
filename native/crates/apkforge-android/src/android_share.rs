//! Android 10+ MediaStore export and Android PackageInstaller intent.
//! Uses JNI bindings to Android framework APIs from Rust; NO user Java source.
//! The OS may require permission to install apps from unknown sources.
use jni::{JValue, JavaVM, jni_sig, jni_str, objects::JObject, refs::Global};
use std::{error::Error, fs::File, io::Read, path::Path};
use winit::platform::android::activity::AndroidApp;

fn check_basename(name: &str, mime: &str, launch_installer: bool) -> Result<(), Box<dyn Error>> {
    if name.len() > 120
        || name.is_empty()
        || !((name.ends_with(".apk") && mime == "application/vnd.android.package-archive")
            || (name.ends_with(".zip") && mime == "application/zip" && !launch_installer))
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(char::is_control)
    {
        return Err("invalid APK download filename".into());
    }
    Ok(())
}

/// Copy APK into public Downloads/APKForge using MediaStore, and optionally
/// show the OS package installer. Requires Android API 29+. The returned
/// filename is not itself an installation success confirmation.
pub fn export_signed_apk(
    app: &AndroidApp,
    source: &Path,
    display_name: &str,
    launch_installer: bool,
) -> Result<(), Box<dyn Error>> {
    export_file(
        app,
        source,
        display_name,
        "application/vnd.android.package-archive",
        launch_installer,
    )
}

/// Publish an APK or a project ZIP in Android Downloads/APKForge.
pub fn export_file(
    app: &AndroidApp,
    source: &Path,
    display_name: &str,
    mime: &str,
    launch_installer: bool,
) -> Result<(), Box<dyn Error>> {
    check_basename(display_name, mime, launch_installer)?;
    if app.config().sdk_version() < 29 {
        return Err(
            "Для сохранения в Загрузки и установки из приложения нужен Android 10 или новее."
                .into(),
        );
    }
    let len = std::fs::metadata(source)?.len();
    if len == 0 || len > 150 * 1024 * 1024 {
        return Err("APK size out of allowed bounds".into());
    }
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw_activity = app.activity_as_ptr() as jni::sys::jobject;
    let result=vm.attach_current_thread(|env| -> Result<(),Box<dyn Error>> {
        // Borrow AndroidApp's unowned global JNI Activity ref; NEVER delete it.
        let activity=unsafe{env.as_cast_raw::<Global<JObject>>(&raw_activity)?};
        let resolver=env.call_method(
            &activity,jni_str!("getContentResolver"),
            jni_sig!("()Landroid/content/ContentResolver;"),&[]
        )?.l()?;
        let storage=env.new_string("external_primary")?;
        let downloads=env.call_static_method(
            jni_str!("android/provider/MediaStore$Downloads"),
            jni_str!("getContentUri"),
            jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
            &[JValue::Object(&storage)]
        )?.l()?;
        let values=env.new_object(jni_str!("android/content/ContentValues"),jni_sig!("()V"),&[])?;
        for (key,value) in [
            ("_display_name",display_name),
            ("mime_type",mime),
            ("relative_path","Download/APKForge/")
        ]{
            let jk=env.new_string(key)?;
            let jv=env.new_string(value)?;
            env.call_method(&values,jni_str!("put"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                &[JValue::Object(&jk),JValue::Object(&jv)])?;
        }
        // IS_PENDING=1 hides incomplete files until contents are committed.
        let pending_key=env.new_string("is_pending")?;
        let one=env.call_static_method(
            jni_str!("java/lang/Integer"),jni_str!("valueOf"),
            jni_sig!("(I)Ljava/lang/Integer;"),&[JValue::Int(1)]
        )?.l()?;
        env.call_method(&values,jni_str!("put"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/Integer;)V"),
            &[JValue::Object(&pending_key),JValue::Object(&one)])?;
        let uri=env.call_method(
            &resolver,jni_str!("insert"),
            jni_sig!("(Landroid/net/Uri;Landroid/content/ContentValues;)Landroid/net/Uri;"),
            &[JValue::Object(&downloads),JValue::Object(&values)]
        )?.l()?;
        if uri.is_null() {return Err("MediaStore declined to create destination".into());}
        let write= (|| -> Result<(),Box<dyn Error>> {
            let mode=env.new_string("w")?;
            let stream=env.call_method(&resolver,jni_str!("openOutputStream"),
                jni_sig!("(Landroid/net/Uri;Ljava/lang/String;)Ljava/io/OutputStream;"),
                &[JValue::Object(&uri),JValue::Object(&mode)])?.l()?;
            if stream.is_null(){return Err("MediaStore cannot open output stream".into());}
            let write_result=(||->Result<(),Box<dyn Error>>{
                let mut input=File::open(source)?;
                let mut buffer=[0u8;64*1024];
                let array=env.new_byte_array(buffer.len())?;
                loop{
                    let count=input.read(&mut buffer)?;
                    if count==0{break;}
                    // JNI jbyte is signed; converting the slice preserves its bits.
                    let signed=unsafe{std::slice::from_raw_parts(buffer.as_ptr().cast::<i8>(),count)};
                    array.set_region(env,0,signed)?;
                    env.call_method(&stream,jni_str!("write"),jni_sig!("([BII)V"),
                        &[JValue::Object(&array),JValue::Int(0),JValue::Int(count as i32)])?;
                }
                env.call_method(&stream,jni_str!("flush"),jni_sig!("()V"),&[])?;
                Ok(())
            })();
            if write_result.is_err() && env.exception_check(){ env.exception_clear(); }
            let closed=env.call_method(&stream,jni_str!("close"),jni_sig!("()V"),&[]);
            write_result?;
            closed?;
            let cleared=env.new_object(jni_str!("android/content/ContentValues"),jni_sig!("()V"),&[])?;
            let zero=env.call_static_method(jni_str!("java/lang/Integer"),jni_str!("valueOf"),
                jni_sig!("(I)Ljava/lang/Integer;"),&[JValue::Int(0)])?.l()?;
            env.call_method(&cleared,jni_str!("put"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/Integer;)V"),
                &[JValue::Object(&pending_key),JValue::Object(&zero)])?;
            let null=JObject::null();
            let committed=env.call_method(&resolver,jni_str!("update"),
                jni_sig!("(Landroid/net/Uri;Landroid/content/ContentValues;Ljava/lang/String;[Ljava/lang/String;)I"),
                &[JValue::Object(&uri),JValue::Object(&cleared),JValue::Object(&null),JValue::Object(&null)]
            )?.i()?;
            if committed<1{return Err("MediaStore did not commit export".into());}
            Ok(())
        })();
        if let Err(err)=write {
            if env.exception_check(){env.exception_clear();}
            let null=JObject::null();
            let _=env.call_method(&resolver,jni_str!("delete"),
                jni_sig!("(Landroid/net/Uri;Ljava/lang/String;[Ljava/lang/String;)I"),
                &[JValue::Object(&uri),JValue::Object(&null),JValue::Object(&null)]);
            if env.exception_check(){env.exception_clear();}
            return Err(err);
        }
        if launch_installer {
            let action=env.new_string("android.intent.action.VIEW")?;
            let intent=env.new_object(jni_str!("android/content/Intent"),
                jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&action)])?;
            let mime=env.new_string("application/vnd.android.package-archive")?;
            env.call_method(&intent,jni_str!("setDataAndType"),
                jni_sig!("(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;"),
                &[JValue::Object(&uri),JValue::Object(&mime)])?;
            // FLAG_GRANT_READ_URI_PERMISSION = 1; FLAG_ACTIVITY_NEW_TASK = 0x10000000.
            env.call_method(&intent,jni_str!("addFlags"),
                jni_sig!("(I)Landroid/content/Intent;"),
                &[JValue::Int(0x10000001)])?;
            env.call_method(&activity,jni_str!("startActivity"),
                jni_sig!("(Landroid/content/Intent;)V"),
                &[JValue::Object(&intent)])?;
        }
        Ok(())
    });
    result
}
