//! A small process launcher for APKForge's built-in tools.
//!
//! The Android native bridge can inherit translator locks in the window
//! between fork and exec. Prefer the system's posix_spawn so the child has
//! no app-side callbacks or allocator work. Fall back to std on Android 8.
//! Only explicit environment settings are passed to the native launcher.
mod posix;
use std::{
    fs::File,
    io::{self, PipeReader, PipeWriter},
    os::{
        fd::OwnedFd,
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::{Command, ExitStatus},
};

pub enum Streams {
    Server,
    Tool,
    Task { input: File, capture: bool },
    Terminal(File),
}
enum Process {
    Platform(libc::pid_t),
    Standard(std::process::Child),
}
pub struct Child {
    process: Process,
    status: Option<ExitStatus>,
    pub stdin: Option<PipeWriter>,
    pub stdout: Option<PipeReader>,
    pub stderr: Option<PipeReader>,
}

fn discard() -> io::Result<OwnedFd> {
    Ok(File::options()
        .read(true)
        .write(true)
        .open("/dev/null")?
        .into())
}
fn output(pipe: bool) -> io::Result<(OwnedFd, Option<PipeReader>)> {
    if pipe {
        let (reader, writer) = io::pipe()?;
        Ok((writer.into(), Some(reader)))
    } else {
        Ok((discard()?, None))
    }
}
pub fn spawn(cmd: &mut Command, streams: Streams) -> io::Result<Child> {
    let terminal = matches!(&streams, Streams::Terminal(_));
    let (mut stdin, mut stdout, mut stderr) = (None, None, None);
    let fds = match streams {
        Streams::Terminal(slave) => [
            slave.try_clone()?.into(),
            slave.try_clone()?.into(),
            slave.into(),
        ],
        mode => {
            let (input, out, err) = match mode {
                Streams::Tool => (discard()?, true, true),
                Streams::Server => {
                    let (reader, writer) = io::pipe()?;
                    stdin = Some(writer);
                    (reader.into(), true, false)
                }
                Streams::Task { input, capture } => (input.into(), capture, true),
                Streams::Terminal(_) => unreachable!(),
            };
            let (out, reader) = output(out)?;
            stdout = reader;
            let (err, reader) = output(err)?;
            stderr = reader;
            [input, out, err]
        }
    };
    let process = match posix::run(cmd, &fds, terminal)? {
        Some(id) => Process::Platform(id),
        None => {
            let [rd, wr, errors] = fds;
            cmd.stdin(rd).stdout(wr).stderr(errors);
            if terminal {
                // SAFETY: Only async-signal-safe syscalls in the legacy path.
                unsafe {
                    cmd.pre_exec(|| {
                        if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            } else {
                cmd.process_group(0);
            }
            let child = cmd.spawn()?;
            // Do not retain writable pipe handles in the command object.
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            Process::Standard(child)
        }
    };
    Ok(Child {
        process,
        status: None,
        stdin,
        stdout,
        stderr,
    })
}
impl Child {
    pub fn id(&self) -> u32 {
        match &self.process {
            Process::Standard(c) => c.id(),
            Process::Platform(pid) => *pid as u32,
        }
    }
    fn reap(&mut self, block: bool) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }
        let status = match &mut self.process {
            Process::Standard(child) => {
                if block {
                    Some(child.wait()?)
                } else {
                    child.try_wait()?
                }
            }
            Process::Platform(pid) => loop {
                let mut raw = 0;
                // SAFETY: wait for this unreaped child only. raw is writable.
                let rc =
                    unsafe { libc::waitpid(*pid, &mut raw, if block { 0 } else { libc::WNOHANG }) };
                if rc == 0 {
                    break None;
                }
                if rc > 0 {
                    break Some(ExitStatus::from_raw(raw));
                }
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            },
        };
        self.status = status;
        Ok(status)
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.reap(false)
    }
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.stdin.take();
        self.reap(true)?
            .ok_or_else(|| io::Error::other("Не получен статус процесса"))
    }
    pub fn kill(&mut self) -> io::Result<()> {
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        // SAFETY: a live, owned, unreaped child cannot have its PID reused.
        let id = self.id() as libc::pid_t;
        unsafe {
            libc::kill(-id, libc::SIGKILL);
            if libc::kill(id, libc::SIGKILL) != 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::ESRCH) {
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.kill();
            let _ = self.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    fn script(text: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear().args(["-c", text]);
        cmd
    }

    #[test]
    fn server_stdin_can_close_without_losing_response() {
        for _ in 0..12 {
            let mut cmd = script(r#"read -r input && printf "%s\n" "$input"; exit 4"#);
            let mut child = spawn(&mut cmd, Streams::Server).unwrap();
            assert!(matches!(child.process, Process::Platform(_)));
            writeln!(child.stdin.take().unwrap(), "test ' & $(echo payload)").unwrap();
            let mut reply = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut reply)
                .unwrap();
            assert_eq!(reply, "test ' & $(echo payload)\n");
            assert_eq!(child.wait().unwrap().code(), Some(4));
            assert_eq!(child.try_wait().unwrap().unwrap().code(), Some(4));
            child.kill().unwrap();
        }
    }
    #[test]
    fn task_reads_from_file_and_separates_logs() {
        let input = File::open("Cargo.toml").unwrap();
        let mut cmd = script(r#"read -r x; printf "%s" "$x"; printf details >&2"#);
        let mut child = spawn(
            &mut cmd,
            Streams::Task {
                input,
                capture: true,
            },
        )
        .unwrap();
        let (mut out, mut err) = (String::new(), String::new());
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(out, "[package]");
        assert_eq!(err, "details");
    }
    #[test]
    fn dropping_an_active_process_reaps_it() {
        let mut cmd = script("exec sleep 60");
        let child = spawn(&mut cmd, Streams::Tool).unwrap();
        let id = child.id() as libc::pid_t;
        assert_eq!(unsafe { libc::getpgid(id) }, id);
        drop(child);
        assert_eq!(
            unsafe { libc::waitpid(id, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }
    #[test]
    fn rejects_ambiguous_environment_keys() {
        let mut cmd = script("exit 0");
        cmd.env("a=b", "c");
        assert_eq!(
            spawn(&mut cmd, Streams::Tool).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
