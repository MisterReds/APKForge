//! libc's spawn support is optional at our Android 8 minimum SDK.
//! Resolve all functions together and keep the std fallback for API 26–27.
use libc::{
    c_char, c_int, c_short, pid_t, posix_spawn_file_actions_t as Actions, posix_spawnattr_t as Attr,
};
use libloading::os::unix::Library;
use std::{
    ffi::{CString, OsStr},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    process::Command,
    ptr,
};

type Spawn = unsafe extern "C" fn(
    *mut pid_t,
    *const c_char,
    *const Actions,
    *const Attr,
    *const *const c_char,
    *const *const c_char,
) -> c_int;
type Init<T> = unsafe extern "C" fn(*mut T) -> c_int;
type Dup = unsafe extern "C" fn(*mut Actions, c_int, c_int) -> c_int;
type Chdir = unsafe extern "C" fn(*mut Actions, *const c_char) -> c_int;
type SetFlags = unsafe extern "C" fn(*mut Attr, c_short) -> c_int;
type SetGroup = unsafe extern "C" fn(*mut Attr, pid_t) -> c_int;

struct Api {
    spawn: Spawn,
    attr_init: Init<Attr>,
    attr_destroy: Init<Attr>,
    flags: SetFlags,
    group: SetGroup,
    actions_init: Init<Actions>,
    actions_destroy: Init<Actions>,
    dup: Dup,
    chdir: Option<Chdir>,
}

impl Api {
    fn resolve() -> Option<Self> {
        let lib = Library::this();
        // SAFETY: prototypes are from spawn.h, resolved from process-lifetime
        // libc. A missing symbol never reaches a call through a null pointer.
        unsafe {
            Some(Self {
                spawn: *lib.get(b"posix_spawn\0").ok()?,
                attr_init: *lib.get(b"posix_spawnattr_init\0").ok()?,
                attr_destroy: *lib.get(b"posix_spawnattr_destroy\0").ok()?,
                flags: *lib.get(b"posix_spawnattr_setflags\0").ok()?,
                group: *lib.get(b"posix_spawnattr_setpgroup\0").ok()?,
                actions_init: *lib.get(b"posix_spawn_file_actions_init\0").ok()?,
                actions_destroy: *lib.get(b"posix_spawn_file_actions_destroy\0").ok()?,
                dup: *lib.get(b"posix_spawn_file_actions_adddup2\0").ok()?,
                chdir: lib
                    .get::<Chdir>(b"posix_spawn_file_actions_addchdir_np\0")
                    .ok()
                    .map(|f| *f),
            })
        }
    }
}

struct Resource<T> {
    value: T,
    destroy: Init<T>,
}
impl<T> Resource<T> {
    // SAFETY: must be matching libc initializer/destructor for T.
    unsafe fn init(init: Init<T>, destroy: Init<T>) -> io::Result<Self> {
        let mut value = MaybeUninit::uninit();
        unsafe {
            check(init(value.as_mut_ptr()))?;
            Ok(Self {
                value: value.assume_init(),
                destroy,
            })
        }
    }
}
impl<T> Drop for Resource<T> {
    fn drop(&mut self) {
        // SAFETY: one destroy for every successful init.
        unsafe {
            (self.destroy)(&mut self.value);
        }
    }
}
fn check(rc: c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

const ANDROID: bool = cfg!(target_os = "android");
const SETSID: &str = if ANDROID {
    "/system/bin/setsid"
} else {
    "/usr/bin/setsid"
};
const SHELL: &str = if ANDROID { "/system/bin/sh" } else { "/bin/sh" };

fn pointers(data: &[CString]) -> Vec<*const c_char> {
    data.iter()
        .map(|s| s.as_ptr())
        .chain([ptr::null()])
        .collect()
}
fn cstr(s: &OsStr) -> io::Result<CString> {
    Ok(CString::new(s.as_bytes())?)
}

pub fn run(cmd: &Command, fds: &[OwnedFd; 3], terminal: bool) -> io::Result<Option<pid_t>> {
    let Some(api) = Api::resolve() else {
        return Ok(None);
    };
    if terminal && !Path::new(SETSID).is_file() {
        return Ok(None);
    }
    run_with(&api, cmd, fds, terminal).map(Some)
}

fn run_with(api: &Api, cmd: &Command, fds: &[OwnedFd; 3], terminal: bool) -> io::Result<pid_t> {
    let cwd = cmd
        .get_current_dir()
        .map(|p| cstr(p.as_os_str()))
        .transpose()?;
    let mut args = vec![];
    if terminal {
        // setsid -c creates a new session and acquires the slave on fd 0.
        args.extend([CString::new(SETSID)?, CString::new("-c")?]);
    }
    if let Some(dir) = cwd.as_ref().filter(|_| api.chdir.is_none()) {
        // Older libc: paths and arguments stay out of the shell program.
        args.extend([
            CString::new(SHELL)?,
            CString::new("-c")?,
            CString::new(r#"cd "$1" || exit 126; shift; exec "$@""#)?,
            CString::new("apkforge")?,
            dir.clone(),
        ]);
    }
    args.push(cstr(cmd.get_program())?);
    for arg in cmd.get_args() {
        args.push(cstr(arg)?);
    }
    let mut env = Vec::new();
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            if key.as_bytes().contains(&b'=') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid environment key",
                ));
            }
            let mut line = key.to_os_string();
            line.push("=");
            line.push(value);
            env.push(cstr(&line)?);
        }
    }
    let argv = pointers(&args);
    let envp = pointers(&env);
    // SAFETY: sources and C strings live through the synchronous spawn.
    // Both arrays are null terminated. No user code executes after vfork.
    unsafe {
        let mut attrs = Resource::init(api.attr_init, api.attr_destroy)?;
        let mut actions = Resource::init(api.actions_init, api.actions_destroy)?;
        // Bionic's POSIX_SPAWN_USEVFORK avoids fork in translated processes.
        let mut flags = if ANDROID { 64 } else { 0 };
        if !terminal {
            flags |= libc::POSIX_SPAWN_SETPGROUP as c_short;
            check((api.group)(&mut attrs.value, 0))?;
        }
        check((api.flags)(&mut attrs.value, flags))?;
        if let (Some(chdir), Some(dir)) = (api.chdir, &cwd) {
            check(chdir(&mut actions.value, dir.as_ptr()))?;
        }
        for (dst, src) in fds.iter().enumerate() {
            check((api.dup)(&mut actions.value, src.as_raw_fd(), dst as c_int))?;
        }
        let mut pid = 0;
        check((api.spawn)(
            &mut pid,
            argv[0],
            &actions.value,
            &attrs.value,
            argv.as_ptr(),
            envp.as_ptr(),
        ))?;
        if pid <= 0 {
            return Err(io::Error::other("invalid child PID"));
        }
        Ok(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[test]
    fn older_libc_uses_positional_args_for_workdir_and_payload() {
        let mut api = Api::resolve().unwrap();
        api.chdir = None;
        let path =
            std::env::temp_dir().join(format!("forge cwd ' $(echo hi) {}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(&path)
            .env_clear()
            .env("VALUE", "' $HOME")
            .args([
                "-c",
                r#"printf "%s:%s:%s" "$PWD" "$VALUE" "$1""#,
                "sh",
                "$(echo hi)",
            ]);
        let (mut reader, w) = io::pipe().unwrap();
        let fds = [
            super::super::discard().unwrap(),
            w.into(),
            super::super::discard().unwrap(),
        ];
        let pid = run_with(&api, &cmd, &fds, false).unwrap();
        drop(fds);
        let mut s = String::new();
        reader.read_to_string(&mut s).unwrap();
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0);
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(s, format!("{}:' $HOME:$(echo hi)", path.display()));
    }
}
