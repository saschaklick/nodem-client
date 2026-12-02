//! `--attach`: connects to the local control socket (a Unix socket, or a named pipe on Windows) of
//! a client that is running (detached, or in another terminal), so that commands can be typed here and the replies read here.

use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::lineedit::Editor;
use crate::pidfile;
use crate::store;
use crate::transport;

/// The instance directory a target names: an instance of the conf dir, a pid, or the path of a
/// device config (the file, or the directory holding it).
fn resolve(conf: &Path, target: &str) -> Result<PathBuf, String> {
    if store::valid_id(target) && conf.join(target).is_dir() {
        return Ok(conf.join(target));
    }
    if let Ok(pid) = target.parse::<u32>() {
        let found = std::fs::read_dir(conf)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|dir| dir.is_dir() && pidfile::running(dir) == Some(pid));
        return found.ok_or_else(|| format!("no running instance with pid {pid} in {}", conf.display()));
    }
    let path = Path::new(target);
    if path.is_file() {
        return Ok(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf());
    }
    if path.is_dir() {
        return Ok(path.to_path_buf());
    }
    Err(format!("{target}: not an instance of {}, a pid or a path", conf.display()))
}

/// The directory of a running instance, and its pid.
fn find(conf: &Path, target: Option<&str>) -> Result<(u32, PathBuf), String> {
    let dir = match target {
        Some(target) => resolve(conf, target)?,
        None => {
            let mut ids = store::instances(conf);
            match ids.len() {
                1 => conf.join(ids.remove(0)),
                0 => return Err(format!("no instance in {}", conf.display())),
                _ => return Err(format!("{} instances in {}, say which one to attach to:\n  {}", ids.len(), conf.display(), ids.join("\n  "))),
            }
        }
    };
    let pid = pidfile::running(&dir).ok_or_else(|| format!("no client is running in {}", dir.display()))?;
    Ok((pid, dir))
}

/// What is typed (or piped) here to the client, and what it answers here, as it comes: bytes,
/// so that binary commands (packages) pass unchanged. Until stdin ends, the client closes the
/// connection or its process is gone.
pub fn run(conf: &Path, target: Option<&str>) -> Result<(), String> {
    use interprocess::local_socket::Stream;
    use interprocess::local_socket::traits::Stream as _;
    let (pid, dir) = find(conf, target)?;
    let name = transport::local_name(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut stream = Stream::connect(name).map_err(|e| format!("pid {pid}: cannot connect to {}: {e}", dir.display()))?;
    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
    eprintln!("nodem-client: attached to pid {pid} ({})", dir.display());
    if io::stdin().is_terminal() {
        return terminal(stream, pid, &dir);
    }

    let (input, chunks) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 4096];
        // an empty chunk: the end
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || input.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
        let _ = input.send(Vec::new());
    });

    let mut stdout = io::stdout();
    let mut buf = [0u8; 4096];
    let mut last_check = Instant::now();
    // after stdin ended: the answers still on their way
    let mut draining: Option<Instant> = None;
    loop {
        while let Ok(chunk) = chunks.try_recv() {
            if chunk.is_empty() {
                draining = Some(Instant::now());
            } else {
                write_all(&mut stream, &chunk).map_err(|e| format!("connection lost: {e}"))?;
            }
        }
        match stream.read(&mut buf) {
            Ok(0) => {
                eprintln!("nodem-client: the client closed the connection");
                return Ok(());
            }
            Ok(n) => {
                let _ = stdout.write_all(&buf[..n]).and_then(|_| stdout.flush());
                draining = draining.map(|_| Instant::now());
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("connection lost: {e}")),
        }
        if draining.is_some_and(|at| at.elapsed() > Duration::from_millis(500)) {
            return Ok(());
        }
        if last_check.elapsed() >= Duration::from_millis(500) {
            last_check = Instant::now();
            if pidfile::running(&dir).is_none() {
                eprintln!("nodem-client: the client (pid {pid}) has ended; connection closed");
                return Ok(());
            }
        }
    }
}

/// Writes it all to a stream that does not block.
fn write_all(stream: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// At a terminal: a line editor with history (arrows, home/end, backspace/delete, ctrl-a/e/u/k/w,
/// paste), where what the client says is printed above the line being typed.
fn terminal(mut stream: interprocess::local_socket::Stream, pid: u32, dir: &Path) -> Result<(), String> {
    use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use crossterm::{cursor, queue, terminal as term};

    const PROMPT: &str = "> ";

    struct Raw;
    impl Raw {
        fn on() -> io::Result<Self> {
            term::enable_raw_mode()?;
            let _ = crossterm::execute!(io::stdout(), event::EnableBracketedPaste);
            Ok(Raw)
        }
    }
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = crossterm::execute!(io::stdout(), event::DisableBracketedPaste);
            let _ = term::disable_raw_mode();
            println!();
        }
    }

    fn draw(ed: &Editor) -> io::Result<()> {
        let mut out = io::stdout();
        queue!(out, cursor::MoveToColumn(0), term::Clear(term::ClearType::CurrentLine))?;
        write!(out, "{PROMPT}{}", ed.text())?;
        queue!(out, cursor::MoveToColumn((PROMPT.len() + ed.cursor()).min(u16::MAX as usize) as u16))?;
        out.flush()
    }

    let io_err = |e: io::Error| e.to_string();
    let mut ed = Editor::default();
    let _raw = Raw::on().map_err(io_err)?;
    draw(&ed).map_err(io_err)?;
    let mut buf = [0u8; 4096];
    let mut last_check = Instant::now();
    loop {
        // what the client says goes above the line
        match stream.read(&mut buf) {
            Ok(0) => {
                drop(_raw);
                eprintln!("nodem-client: the client closed the connection");
                return Ok(());
            }
            Ok(n) => {
                let mut out = io::stdout();
                let text = String::from_utf8_lossy(&buf[..n]).replace("\r\n", "\n").replace('\n', "\r\n");
                queue!(out, cursor::MoveToColumn(0), term::Clear(term::ClearType::CurrentLine)).map_err(io_err)?;
                out.write_all(text.as_bytes()).map_err(io_err)?;
                if !text.ends_with('\n') {
                    out.write_all(b"\r\n").map_err(io_err)?;
                }
                draw(&ed).map_err(io_err)?;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("connection lost: {e}")),
        }

        if event::poll(Duration::from_millis(10)).map_err(io_err)? {
            let mut send = Vec::new();
            match event::read().map_err(io_err)? {
                Event::Key(KeyEvent { code, modifiers, kind, .. }) if kind != KeyEventKind::Release => {
                    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
                    let alt = modifiers.contains(KeyModifiers::ALT);
                    match code {
                        KeyCode::Enter => {
                            send.push(ed.submit());
                            write!(io::stdout(), "\r\n").map_err(io_err)?;
                        }
                        KeyCode::Char('c') if ctrl => return Ok(()),
                        KeyCode::Char('d') if ctrl && ed.is_empty() => return Ok(()),
                        KeyCode::Char('d') if ctrl => ed.delete(),
                        KeyCode::Char('a') if ctrl => ed.home(),
                        KeyCode::Char('e') if ctrl => ed.end(),
                        KeyCode::Char('b') if ctrl => ed.left(),
                        KeyCode::Char('f') if ctrl => ed.right(),
                        KeyCode::Char('p') if ctrl => ed.up(),
                        KeyCode::Char('n') if ctrl => ed.down(),
                        KeyCode::Char('u') if ctrl => ed.kill_to_start(),
                        KeyCode::Char('k') if ctrl => ed.kill_to_end(),
                        KeyCode::Char('w') if ctrl => ed.delete_word(),
                        KeyCode::Char('b') if alt => ed.word_left(),
                        KeyCode::Char('f') if alt => ed.word_right(),
                        KeyCode::Char(c) if !ctrl && !alt => ed.insert(c),
                        KeyCode::Left if ctrl || alt => ed.word_left(),
                        KeyCode::Right if ctrl || alt => ed.word_right(),
                        KeyCode::Left => ed.left(),
                        KeyCode::Right => ed.right(),
                        KeyCode::Home => ed.home(),
                        KeyCode::End => ed.end(),
                        KeyCode::Up => ed.up(),
                        KeyCode::Down => ed.down(),
                        KeyCode::Backspace => ed.backspace(),
                        KeyCode::Delete => ed.delete(),
                        _ => {}
                    }
                }
                Event::Paste(text) => send = ed.paste(&text),
                _ => {}
            }
            for line in send {
                write_all(&mut stream, format!("{line}\r\n").as_bytes()).map_err(|e| format!("connection lost: {e}"))?;
            }
            draw(&ed).map_err(io_err)?;
        }

        if last_check.elapsed() >= Duration::from_millis(500) {
            last_check = Instant::now();
            if pidfile::running(dir).is_none() {
                drop(_raw);
                eprintln!("nodem-client: the client (pid {pid}) has ended; connection closed");
                return Ok(());
            }
        }
    }
}
