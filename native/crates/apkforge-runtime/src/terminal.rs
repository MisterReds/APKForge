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

pub const TERMINAL_COLS: u16 = 52;
const COLS: u16 = TERMINAL_COLS;
const ROWS: u16 = 24;
pub use vt100::Color as TerminalColor;

#[derive(Default)]
pub struct TerminalScreen {
    pub text: String,
    pub spans: Vec<TerminalSpan>,
}
pub struct TerminalSpan {
    pub text: String,
    pub fg: TerminalColor,
    pub bg: TerminalColor,
    pub inverse: bool,
}
impl TerminalScreen {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    fn read(screen: &vt100::Screen) -> Self {
        let mut frame = Self {
            text: screen.contents(),
            spans: Vec::new(),
        };
        let cursor = (!screen.hide_cursor()).then(|| screen.cursor_position());
        let mut blank_lines = 0;
        for row in 0..ROWS {
            let mut spaces = 0;
            for col in 0..COLS {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let fg = cell.fgcolor();
                let bg = cell.bgcolor();
                let inverse = cell.inverse() ^ (cursor == Some((row, col)));
                let text = cell.contents();
                if matches!(text, "" | " ") && bg == TerminalColor::Default && !inverse {
                    spaces += 1;
                    continue;
                }
                if blank_lines > 0 || spaces > 0 {
                    frame.spans.push(TerminalSpan {
                        text: "\n".repeat(blank_lines) + &" ".repeat(spaces),
                        fg: TerminalColor::Default,
                        bg: TerminalColor::Default,
                        inverse: false,
                    });
                    spaces = 0;
                    blank_lines = 0;
                }
                let text = if text.is_empty() { " " } else { text };
                if let Some(prev) = frame
                    .spans
                    .last_mut()
                    .filter(|s| s.fg == fg && s.bg == bg && s.inverse == inverse)
                {
                    prev.text.push_str(text);
                } else {
                    frame.spans.push(TerminalSpan {
                        text: text.into(),
                        fg,
                        bg,
                        inverse,
                    });
                }
            }
            blank_lines += 1;
        }
        frame
    }
}

pub enum TerminalEvent {
    Screen(TerminalScreen),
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
    /// Start a user-approved process with a 52×24 mobile PTY.
    /// Use PRootConfig::prepare() to provide a PRoot command.
    /// The caller must gate access behind an explicit UI action.
    pub fn start(mut command: Command) -> io::Result<Self> {
        let mut master_fd = -1;
        let mut slave_fd = -1;
        let mut winsize = libc::winsize {
            ws_row: ROWS,
            ws_col: COLS,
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
        // Do not block worker on PTY when there is no output.
        let fd = master.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let child = command.spawn()?;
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
        if line.len() > 4096 || line.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Отправь одну строку до 4096 байт без управляющих символов.",
            ));
        }
        let mut bytes = line.as_bytes().to_vec();
        // The TTY maps CR to NL in cooked mode. Full-screen programs expect CR.
        bytes.push(b'\r');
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
        std::num::NonZeroU16::new(ROWS).unwrap(),
        std::num::NonZeroU16::new(COLS).unwrap(),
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
            // The screen is bounded to 24 x 52 cells, even if a command
            // continuously produces unbounded output.
            let screen = TerminalScreen::read(parser.screen());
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
        let _ = events.try_send(TerminalEvent::Screen(TerminalScreen::read(parser.screen())));
    }
    if child.try_wait().ok().flatten().is_none() {
        // Process has its own session. Close the controlling terminal to
        // interrupt any foreground job and terminate remaining session leader.
        let pid = child.id() as libc::pid_t;
        unsafe {
            libc::kill(-pid, libc::SIGHUP);
        }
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
            if let Some(TerminalEvent::Screen(text)) = term.try_event() {
                screen = text.text;
                if screen.contains("PTY-hello") {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(screen.contains("PTY-hello"), "screen={screen:?}");
        assert!(term.send_line(&"a".repeat(5000)).is_err());
        assert!(term.send_line("two\ncommands").is_err());
    }
    #[test]
    fn raw_enter_and_selection_survive_a_mobile_pty() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", r#"stty raw -echo; printf '\033[7mReady\033[0m'; test "$(dd bs=1 count=1 2>/dev/null|od -An -tu1|tr -d ' ')" = 13 && printf 'Accepted'"#]);
        let term = TerminalSession::start(cmd).unwrap();
        let start = Instant::now();
        let mut sent = false;
        while start.elapsed() < Duration::from_secs(6) {
            if let Some(TerminalEvent::Screen(frame)) = term.try_event() {
                if !sent
                    && frame
                        .spans
                        .iter()
                        .any(|s| s.inverse && s.text.trim() == "Ready")
                {
                    term.send_line("").unwrap();
                    sent = true;
                } else if frame.text.contains("Accepted") {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("no selected menu item or wrong key");
    }
}
