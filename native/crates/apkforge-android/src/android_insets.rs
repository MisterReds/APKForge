//! NativeActivity draws edge-to-edge on Android 15 when targeting API 35.
//! Ask WindowManager for system bars and cutouts in physical pixels.
use jni::{JValue, JavaVM, jni_sig, jni_str, objects::JObject, refs::Global};
use winit::platform::android::activity::AndroidApp;

fn root_insets<'local>(
    env: &mut jni::Env<'local>,
    activity: &JObject<'_>,
) -> jni::errors::Result<JObject<'local>> {
    let window = env
        .call_method(
            activity,
            jni_str!("getWindow"),
            jni_sig!("()Landroid/view/Window;"),
            &[],
        )?
        .l()?;
    let view = env
        .call_method(
            &window,
            jni_str!("getDecorView"),
            jni_sig!("()Landroid/view/View;"),
            &[],
        )?
        .l()?;
    env.call_method(
        &view,
        jni_str!("getRootWindowInsets"),
        jni_sig!("()Landroid/view/WindowInsets;"),
        &[],
    )?
    .l()
}

/// The caller is responsible for checking that this window is edge-to-edge.
pub fn read(app: &AndroidApp) -> jni::errors::Result<[i32; 4]> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw = app.activity_as_ptr() as jni::sys::jobject;
    vm.attach_current_thread(|env| {
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let manager = env
            .call_method(
                &activity,
                jni_str!("getWindowManager"),
                jni_sig!("()Landroid/view/WindowManager;"),
                &[],
            )?
            .l()?;
        let metrics = env
            .call_method(
                &manager,
                jni_str!("getCurrentWindowMetrics"),
                jni_sig!("()Landroid/view/WindowMetrics;"),
                &[],
            )?
            .l()?;
        let insets = env
            .call_method(
                &metrics,
                jni_str!("getWindowInsets"),
                jni_sig!("()Landroid/view/WindowInsets;"),
                &[],
            )?
            .l()?;
        let types = jni_str!("android/view/WindowInsets$Type");
        let bars = env
            .call_static_method(types, jni_str!("systemBars"), jni_sig!("()I"), &[])?
            .i()?;
        let cutout = env
            .call_static_method(types, jni_str!("displayCutout"), jni_sig!("()I"), &[])?
            .i()?;
        let gestures = env
            .call_static_method(
                types,
                jni_str!("mandatorySystemGestures"),
                jni_sig!("()I"),
                &[],
            )?
            .i()?;
        let root = root_insets(env, &activity)?;
        let mut pixels = [0; 4];
        // The window metrics may be available before the view is attached.
        // On resume, either source can temporarily lag behind the other.
        for source in [&insets, &root] {
            if source.is_null() {
                continue;
            }
            let safe = env
                .call_method(
                    source,
                    jni_str!("getInsetsIgnoringVisibility"),
                    jni_sig!("(I)Landroid/graphics/Insets;"),
                    &[JValue::Int(bars | cutout | gestures)],
                )?
                .l()?;
            let sides = [
                jni_str!("left"),
                jni_str!("top"),
                jni_str!("right"),
                jni_str!("bottom"),
            ];
            for (value, side) in pixels.iter_mut().zip(sides) {
                *value = (*value).max(env.get_field(&safe, side, jni_sig!("I"))?.i()?);
            }
        }
        Ok(pixels)
    })
}

/// Android 15 edge-to-edge surfaces stay full size when the IME is visible.
/// Read current, rather than maximum, insets from the attached window.
pub fn keyboard(app: &AndroidApp) -> jni::errors::Result<i32> {
    if app.config().sdk_version() < 35 {
        return Ok(0);
    }
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let raw = app.activity_as_ptr() as jni::sys::jobject;
    vm.attach_current_thread(|env| {
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let root = root_insets(env, &activity)?;
        if root.is_null() {
            return Ok(0);
        }
        let ime = env
            .call_static_method(
                jni_str!("android/view/WindowInsets$Type"),
                jni_str!("ime"),
                jni_sig!("()I"),
                &[],
            )?
            .i()?;
        let safe = env
            .call_method(
                &root,
                jni_str!("getInsets"),
                jni_sig!("(I)Landroid/graphics/Insets;"),
                &[JValue::Int(ime)],
            )?
            .l()?;
        env.get_field(&safe, jni_str!("bottom"), jni_sig!("I"))?.i()
    })
}
