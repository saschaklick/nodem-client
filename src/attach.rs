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
    if store::has_wildcard(target) {
        // one running instance has to match
        let up: Vec<String> = store::expand(conf, target)?.into_iter().filter(|id| pidfile::running(&conf.join(id)).is_some()).collect();
        return match up.as_slice() {
            [id] => Ok(conf.join(id)),
            [] => Err(format!("no running instance matches {target:?} in {}", conf.display())),
            _ => Err(format!("{} running instances match {target:?}, say which one to attach to:\n  {}", up.len(), up.join("\n  "))),
        };
    }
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
            // only instances that seem up: a stale pid file (its lock is gone) is no instance
            let mut up: Vec<(String, u32)> = store::instances(conf).into_iter().filter_map(|id| pidfile::running(&conf.join(&id)).map(|pid| (id, pid))).collect();
            match up.len() {
                1 => conf.join(up.remove(0).0),
                0 => return Err(format!("no running instance in {}", conf.display())),
                _ => {
                    let list: Vec<String> = up.iter().map(|(id, pid)| format!("{id} (pid {pid})")).collect();
                    return Err(format!("{} running instances in {}, say which one to attach to:\n  {}", up.len(), conf.display(), list.join("\n  ")));
                }
            }
        }
    };
    let pid = pidfile::running(&dir).ok_or_else(|| {
        if dir.join("pid").exists() {
            format!("no client is running in {} (the pid file is stale, its process is gone)", dir.display())
        } else {
            format!("no client is running in {}", dir.display())
        }
    })?;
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

/// `--command`: sends the commands to every instance that is up (or to the targets, if given),
/// prints what each answers, and does not stay attached. Whether all went well.
pub fn command(conf: &Path, targets: &[String], commands: &[String]) -> Result<bool, String> {
    let dirs: Vec<PathBuf> = if targets.is_empty() {
        let mut up: Vec<PathBuf> = store::instances(conf).into_iter().map(|id| conf.join(id)).filter(|dir| pidfile::running(dir).is_some()).collect();
        if up.is_empty() {
            return Err(format!("no running instance in {}", conf.display()));
        }
        up.sort();
        up
    } else {
        targets.iter().map(|t| resolve(conf, t)).collect::<Result<_, _>>()?
    };
    // the same directory twice (a shell turned `*` into names, `.` among them) is sent to once
    let mut seen: Vec<PathBuf> = Vec::new();
    let dirs: Vec<PathBuf> = dirs.into_iter().filter(|d| std::fs::canonicalize(d).ok().is_none_or(|c| if seen.contains(&c) { false } else { seen.push(c); true })).collect();
    let mut all_ok = true;
    // one line is enough to say that things that are not instances are not running
    let mut said_down = false;
    for dir in &dirs {
        let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
        match send_commands(dir, commands) {
            Ok(replies) => {
                for (command, reply) in commands.iter().zip(&replies) {
                    all_ok &= reply.ok;
                    if dirs.len() > 1 || commands.len() > 1 {
                        println!("[{name}] {command}");
                    }
                    if !reply.text.is_empty() {
                        println!("{}", reply.text);
                    }
                    if !reply.ok {
                        eprintln!("nodem-client: {name}: {command}: failed (code {})", reply.code.map_or("?".into(), |c| c.to_string()));
                    }
                }
            }
            Err(e) => {
                all_ok = false;
                let down = e == NOT_RUNNING;
                if !down || !std::mem::replace(&mut said_down, true) {
                    eprintln!("nodem-client: {name}: {e}");
                }
            }
        }
    }
    Ok(all_ok)
}

/// The code of a result line: a prefix of letters, `.`, `_`, `#` or `^` (or none) and one digit.
fn result_code(line: &str) -> Option<u8> {
    let (digit, prefix) = line.as_bytes().split_last()?;
    (digit.is_ascii_digit() && prefix.iter().all(|b| b.is_ascii_alphabetic() || matches!(b, b'.' | b'_' | b'#' | b'^'))).then(|| digit - b'0')
}

const NOT_RUNNING: &str = "no client is running";

struct Reply {
    text: String,
    code: Option<u32>,
    ok: bool,
}

/// Sends the commands one by one to the client of `dir`, each answered with a "#<code>" line.
fn send_commands(dir: &Path, commands: &[String]) -> Result<Vec<Reply>, String> {
    use interprocess::local_socket::Stream;
    use interprocess::local_socket::traits::Stream as _;
    let pid = pidfile::running(dir).ok_or(NOT_RUNNING)?;
    let name = transport::local_name(dir).map_err(|e| e.to_string())?;
    let mut stream = Stream::connect(name).map_err(|e| format!("pid {pid}: cannot connect: {e}"))?;
    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut pending = String::new();
    let mut buf = [0u8; 4096];
    let mut replies = Vec::new();
    for command in commands {
        write_all(&mut stream, format!("{command}\n").as_bytes()).map_err(|e| format!("connection lost: {e}"))?;
        let until = Instant::now() + Duration::from_secs(10);
        let reply = loop {
            // the reply ends with the first line that is a result: a prefix ("#", "vm.", "dom.",
            // "pkg", or none) and the code as a digit
            let end = pending.split_inclusive('\n').scan(0usize, |at, line| {
                *at += line.len();
                Some((*at, line))
            }).find(|(_, line)| result_code(line.trim_end()).is_some());
            if let Some((at, line)) = end {
                let code = result_code(line.trim_end()).map(u32::from);
                let text = pending[..at - line.len()].trim_end().replace("\r\n", "\n");
                pending.drain(..at);
                break Reply { text, code, ok: code == Some(0) };
            }
            if Instant::now() >= until {
                return Err(format!("{command}: no answer"));
            }
            match stream.read(&mut buf) {
                Ok(0) => return Err("the client closed the connection".into()),
                Ok(n) => pending.push_str(&String::from_utf8_lossy(&buf[..n])),
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => thread::sleep(Duration::from_millis(10)),
                Err(e) => return Err(format!("connection lost: {e}")),
            }
        };
        replies.push(reply);
    }
    Ok(replies)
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
                write_all(&mut stream, format!("{line}\n").as_bytes()).map_err(|e| format!("connection lost: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::result_code;

    #[test]
    fn result_lines() {
        assert_eq!((result_code("0"), result_code("#0"), result_code("vm.2"), result_code("pkg0")), (Some(0), Some(0), Some(2), Some(0)));
        assert_eq!((result_code(""), result_code("rgb332,std,control"), result_code("page 1"), result_code("12")), (None, None, None, None));
    }
}
