//! Isolated integration test for API 35+ application UIDs. The release build
//! never enables this feature or bundles the Debian test asset.
#[cfg(feature = "qwen-agent")]
mod codex;
use super::{ForgeApp, ProjectKind, releases};
use std::{fs, io, path::PathBuf, time::Duration};
use winit::platform::android::activity::{AndroidApp, MainEvent, PollEvent};

pub(super) fn launch(activity: AndroidApp, root: PathBuf) {
    let instance = activity.clone();
    std::thread::spawn(move || {
        if let Err(error) = exercise(instance, root) {
            log::error!("AF_PROBE FAIL {error}");
        }
    });
    let mut stop = false;
    while !stop {
        activity.poll_events(Some(Duration::from_secs(1)), |event| {
            if matches!(event, PollEvent::Main(MainEvent::Destroy)) {
                stop = true;
            }
        });
    }
}

fn exercise(activity: AndroidApp, root: PathBuf) -> releases::Result<()> {
    if !root
        .components()
        .any(|p| p.as_os_str() == "org.apkforge.mobile.verify")
    {
        return Err("wrong QA package".into());
    }
    let mut app = ForgeApp::new(root.clone());
    app.android_app = Some(activity.clone());
    let store = app.store.as_ref().ok_or("storage")?;
    let mut cfg = app.proot_config()?;
    let android = std::process::Command::new("/system/bin/sh")
        .args([
            "-c",
            "uname -m && getprop ro.build.version.sdk && getenforce",
        ])
        .output()?;
    log::info!(
        "AF_PROBE Android {:?}",
        String::from_utf8_lossy(&android.stdout)
    );
    let p = store.create("QA · пример", ProjectKind::Html)?;
    let hash = store.source_hash(&p.id)?;
    let record = releases::build(
        store,
        &p.id,
        releases::Input::Html(include_bytes!("../assets/html-runtime.apk")),
        &hash,
    )?;
    let verified = record.verified_path(store)?;
    log::info!(
        "AF_PROBE signed HTML {} bytes, code {}",
        fs::metadata(verified)?.len(),
        record.code
    );
    #[cfg(feature = "qwen-agent")]
    if activity.asset_manager().open(c"qa-codex-local").is_some() {
        codex::run(&app, &p.id, &record)?;
        log::info!("AF_PROBE PASS");
        return Ok(());
    }
    let online = activity
        .asset_manager()
        .open(c"qa-download-debian")
        .is_some();
    if online {
        // Never let an earlier import satisfy the install button test.
        cfg.runtime_dir = cfg.app_files_dir.join("qa-debian-download");
        cfg.rootfs = cfg.runtime_dir.join("rootfs");
    }
    if cfg.rootfs.exists() {
        return Err(
            "QA rootfs already exists. Use a fresh test profile for an installation test.".into(),
        );
    }
    if online {
        let plan = apkforge_runtime::InstallPlan::new(
            &cfg.rootfs,
            apkforge_runtime::ToolchainTask::Debian,
        );
        let version = plan.execute(&cfg, |step| {
            let stage = step.lines().last().unwrap_or_default();
            if !stage.ends_with('%') || stage.ends_with("0%") {
                log::info!("AF_PROBE install {stage}");
            }
        })?;
        log::info!("AF_PROBE downloaded Debian {version}");
    } else {
        fs::create_dir_all(&cfg.runtime_dir)?;
        let path = cfg.runtime_dir.join("qa-debian.gz");
        let mut asset = activity
            .asset_manager()
            .open(c"qa-debian.gz")
            .ok_or("missing Debian fixture")?;
        let mut out = fs::File::create(&path)?;
        io::copy(&mut asset, &mut out)?;
        out.sync_all()?;
        drop(out);
        let installed = apkforge_runtime::install_pinned_rootfs(
            &path,
            &cfg.runtime_dir,
            apkforge_runtime::DEBIAN_ARM64_SHA256,
        )?;
        fs::remove_file(path)?;
        log::info!("AF_PROBE Debian installed {} files", installed.files);
    }
    log::info!("AF_PROBE checking guest");
    cfg.probe_guest_execution()?;
    log::info!("AF_PROBE /usr/bin/true OK");
    let output = cfg.run_approved(
        [
            "/bin/sh",
            "-c",
            "/usr/bin/uname -m && /usr/bin/cat /etc/debian_version",
        ],
        None,
        true,
    )?;
    if !output.status.success() {
        return Err(format!("Debian shell {:?}", String::from_utf8_lossy(&output.stderr)).into());
    }
    log::info!(
        "AF_PROBE Debian shell {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    log::info!("AF_PROBE PASS");
    Ok(())
}
