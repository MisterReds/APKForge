//! Host acceptance helper for the same NativeActivity packager used by Android.
#[cfg(feature = "project-keygen")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use apkforge_core::{ProjectKind, ProjectStore};
    use apkforge_packager::{build_unsigned_native, sign_project_apk};
    use std::{path::PathBuf, process::Command};
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err(
            "usage: build_native <compiler/linker wrapper> <empty workspace> <signed.apk>".into(),
        );
    }
    let root = PathBuf::from(&args[1]);
    std::fs::create_dir(&root)?;
    let store = ProjectStore::open(&root)?;
    let project = store.create("APKForge Rust demo", ProjectKind::Rust)?;
    let input = root.join("projects").join(&project.id).join("src/main.rs");
    let library = root.join("libforge_project.so");
    if !Command::new(&args[0])
        .arg(input)
        .arg(&library)
        .status()?
        .success()
    {
        return Err("NativeActivity template did not cross-compile".into());
    }
    let unsigned = root.join("unsigned.apk");
    build_unsigned_native(&store, &project.id, &library, &unsigned)?;
    sign_project_apk(
        &unsigned,
        &args[2],
        root.join("project-signing"),
        &project.id,
    )?;
    Ok(())
}

#[cfg(not(feature = "project-keygen"))]
fn main() {
    eprintln!("Enable the project-keygen feature to run this example.");
    std::process::exit(2);
}
