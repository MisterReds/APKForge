//! Native Android/Linux PTY terminal written in Rust.
//!
//! Android Bionic provides openpty() since API 23. No Termux, Java/Kotlin
//! activity or WebView is needed; terminal emulator uses pure-Rust vt100.
//! Runs the PRoot guest with the same Android UID; **not** a sandbox.
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub enum TerminalEvent {
    Screen(String),
    Exited(Option<i32>),
    Error(String),
}
pub struct TerminalSession {
    input: Sender<Vec<u8>>,
    stop: Sender<()>,
    events: Receiver<TerminalEvent>,
    worker: Option<JoinHandle<()>>,
}
impl TerminalSession {
    /// Start a user-approved process with a real 80x24 PTY.
    /// Use PRootConfig::prepare() to provide a PRoot command.
    /// The caller must gate access behind an explicit UI action.
    pub fn start(mut command: Command) -> io::Result<Self> {
        let mut master_fd = -1;
        let mut slave_fd = -1;
        let mut winsize = libc::winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let code = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut winsize,
            )
        };
        if code < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut master = unsafe { File::from_raw_fd(master_fd) };
        let slave = unsafe { File::from_raw_fd(slave_fd) };
        let stdin = slave.try_clone()?;
        let stdout = slave.try_clone()?;
        command.stdin(Stdio::from(stdin));
        command.stdout(Stdio::from(stdout));
        command.stderr(Stdio::from(slave));
        // Create a distinct session and controlling TTY for bash, line
        // disciplines and Ctrl+C. Only async-signal-safe calls in pre_exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        // Do not block worker on PTY when there is no output.
        let fd = master.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (events_tx, events_rx) = mpsc::sync_channel::<TerminalEvent>(3);
        let worker = thread::spawn(move || {
            worker_loop(child, &mut master, input_rx, stop_rx, events_tx);
        });
        Ok(Self {
            input: input_tx,
            stop: stop_tx,
            events: events_rx,
            worker: Some(worker),
        })
    }
    /// Send a line to the PTY; the terminal line discipline handles echo.
    /// No shell fragments are assembled by APKForge: the user types the line.
    pub fn send_line(&self, line: &str) -> io::Result<()> {
        if line.len() > 4096 || line.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "terminal input too long or contains NUL",
            ));
        }
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        self.send_bytes(&bytes)
    }
    pub fn send_interrupt(&self) -> io::Result<()> {
        self.send_bytes(&[3])
    }
    pub fn send_bytes(&self, data: &[u8]) -> io::Result<()> {
        self.input.send(data.to_vec()).map_err(|_| {
            io::Error::new(io::ErrorKind::BrokenPipe, "terminal session already exited")
        })
    }
    pub fn try_event(&self) -> Option<TerminalEvent> {
        match self.events.try_recv() {
            Ok(e) => Some(e),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(TerminalEvent::Exited(None)),
        }
    }
}
impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        // Worker drains and kills the process in a bounded loop; never
        // synchronously join it on Android's UI thread.
        self.worker.take();
    }
}

fn worker_loop(
    mut child: Child,
    master: &mut File,
    input: Receiver<Vec<u8>>,
    stop: Receiver<()>,
    events: SyncSender<TerminalEvent>,
) {
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(24).unwrap(),
        std::num::NonZeroU16::new(100).unwrap(),
        200,
    );
    let mut buffer = [0u8; 16 * 1024];
    let mut latest = Instant::now();
    let mut changed = true;
    let mut last_exit = None;
    loop {
        if stop.try_recv().is_ok() {
            break;
        }
        while let Ok(data) = input.try_recv() {
            if let Err(e) = master.write_all(&data) {
                if e.kind() != io::ErrorKind::WouldBlock {
                    let _ = events.try_send(TerminalEvent::Error(format!("PTY write: {e}")));
                }
            }
        }
        match master.read(&mut buffer) {
            Ok(n) if n > 0 => {
                parser.process(&buffer[..n]);
                if buffer[..n].windows(4).any(|v| v == b"\x1b[6n") {
                    let (r, c) = parser.screen().cursor_position();
                    let _ = master.write_all(format!("\x1b[{};{}R", r + 1, c + 1).as_bytes());
                }
                changed = true;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
            Err(e) => {
                let _ = events.try_send(TerminalEvent::Error(format!("PTY read: {e}")));
                break;
            }
        }
        if changed && latest.elapsed() >= Duration::from_millis(80) {
            // The screen is bounded to 24 x 100 cells, even if a command
            // continuously produces unbounded output.
            let screen = parser.screen().contents();
            changed = events.try_send(TerminalEvent::Screen(screen)).is_err();
            latest = Instant::now();
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                last_exit = status.code();
                break;
            }
            Ok(None) => {}
            Err(e) => {
                let _ = events.try_send(TerminalEvent::Error(format!("PTY wait: {e}")));
                break;
            }
        }
        thread::sleep(Duration::from_millis(45));
    }
    if changed {
        let _ = events.try_send(TerminalEvent::Screen(parser.screen().contents()));
    }
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    if let Ok(status) = child.wait() {
        if last_exit.is_none() {
            last_exit = status.code();
        }
    }
    let _ = events.send(TerminalEvent::Exited(last_exit));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    #[test]
    fn real_pty_captures_vt100_screen_and_echo() {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("printf 'PTY-hello\\n'");
        let term = TerminalSession::start(cmd).unwrap();
        let started = Instant::now();
        let mut screen = String::new();
        while started.elapsed() < Duration::from_secs(3) {
            if let Some(event) = term.try_event() {
                if let TerminalEvent::Screen(text) = event {
                    screen = text;
                    if screen.contains("PTY-hello") {
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(screen.contains("PTY-hello"), "screen={screen:?}");
        assert!(term.send_line(&"a".repeat(5000)).is_err());
    }
}
