//! Finding files with other programs, such as kiri and fzf.
//!
//! These draw in a terminal and print what was chosen. The command runs from a script in a
//! directory of its own, which also gets the output. That works the same for every terminal,
//! including those that return at once and leave the work to a window that is already open.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use tempfile::TempDir;

const OUTPUT: &str = "output";
const DONE: &str = "done";
/// Held open by the script on Windows, by it and by whatever it starts.
#[cfg(windows)]
const ALIVE: &str = "alive";
/// The script's process ID on Unix.
#[cfg(unix)]
const PID: &str = "pid";

pub struct Pick {
    files: TempDir,
    /// The process that was started lives as long as the terminal, so closing that is noticed.
    pub ends_with_process: bool,
}

impl Pick {
    /// Writes the scripts and returns the command that runs them in `dir`. An empty `terminal`
    /// is the system's own.
    pub fn prepare(command: &str, terminal: &[String], dir: &Path) -> io::Result<(Self, Command)> {
        let files = tempfile::Builder::new().prefix("futae-pick-").tempdir()?;
        let script = write_scripts(command, dir, files.path())?;
        let mut run = match terminal.split_first() {
            Some((program, arguments)) => {
                let mut run = Command::new(program);
                run.args(arguments);
                #[cfg(windows)]
                run.args(["cmd", "/d", "/c"]);
                run.arg(script);
                run
            }
            None => default_terminal(&script),
        };
        run.current_dir(dir);
        let pick = Self {
            files,
            ends_with_process: cfg!(windows) && terminal.is_empty(),
        };
        Ok((pick, run))
    }

    pub fn is_done(&self) -> bool {
        self.files.path().join(DONE).exists()
    }

    /// Whether the script started and then stopped without saying it was done, as when its
    /// terminal was closed. That is the only sign of it from a terminal that hands the script
    /// to a window that is already open and returns at once.
    pub fn is_abandoned(&self) -> bool {
        // In this order: the script says it is done before it stops.
        has_stopped(self.files.path()) && !self.is_done()
    }

    /// What was chosen, or `None` if nothing was. Says so if the command couldn't run.
    pub fn chosen(&self, dir: &Path) -> Result<Option<PathBuf>, String> {
        let output = fs::read(self.files.path().join(OUTPUT)).unwrap_or_default();
        let output = String::from_utf8_lossy(&output);
        let first = output
            .split(['\0', '\n'])
            .map(|line| line.trim_end_matches('\r'))
            .find(|line| !line.is_empty());
        if let Some(line) = first {
            return match path_in(line, dir) {
                Some(path) => Ok(Some(path)),
                None => Err(format!("not a file or directory: {line}")),
            };
        }
        let status = fs::read_to_string(self.files.path().join(DONE)).unwrap_or_default();
        match status.trim() {
            // The shells' ways to say that there is no such command.
            "9009" | "127" => Err("command not found".into()),
            "bad-directory" => Err(format!("cannot open picker directory: {}", dir.display())),
            // No match, and cancelled.
            "" | "0" | "1" | "130" => Ok(None),
            status => Err(format!("failed with exit code {status}")),
        }
    }
}

/// The path a line starts with. `grep` output goes on with `:line:column:text`.
fn path_in(line: &str, dir: &Path) -> Option<PathBuf> {
    let drive_rooted = cfg!(windows)
        && matches!(
            line.as_bytes(),
            [b'A'..=b'Z' | b'a'..=b'z', b':', b'/' | b'\\', ..]
        );
    let ends = line.match_indices(':').map(|(end, _)| end);
    std::iter::once(line.len())
        .chain(ends)
        .filter(|&end| end != 0 && !(drive_rooted && end == 1))
        // Taken literally: a name can start with a space or a `~`.
        .map(|end| dir.join(&line[..end]))
        .find(|path| path.exists())
        .map(|path| std::path::absolute(&path).unwrap_or(path))
}

/// Whether the script started and isn't running any more.
#[cfg(windows)]
fn has_stopped(files: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    // Nobody else may have it open, and it doesn't exist before the script starts.
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(files.join(ALIVE))
        .is_ok()
}

/// Whether the script started and isn't running any more.
#[cfg(unix)]
fn has_stopped(files: &Path) -> bool {
    let pid = fs::read_to_string(files.join(PID)).unwrap_or_default();
    let Some(pid) = pid
        .trim()
        .parse::<libc::pid_t>()
        .ok()
        .filter(|&pid| pid > 0)
    else {
        return false;
    };
    // SAFETY: signal 0 is not sent; it only asks whether the process exists.
    let result = unsafe { libc::kill(pid, 0) };
    result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(windows)]
fn write_scripts(command: &str, dir: &Path, files: &Path) -> io::Result<PathBuf> {
    // A script of its own, so that the redirections apply to all of the command. `chcp` makes
    // cmd read it as UTF-8.
    fs::write(
        files.join("command.cmd"),
        format!("@{command}\r\n@exit /b %errorlevel%\r\n"),
    )?;
    // Holds the file open until the work, and everything it started, has stopped.
    let script = files.join("pick.cmd");
    fs::write(
        &script,
        format!("@call \"%~dp0work.cmd\" 9>\"%~dp0{ALIVE}\"\r\n"),
    )?;
    let dir = dir.to_string_lossy().replace('%', "%%");
    fs::write(
        files.join("work.cmd"),
        format!(
            "@echo off\r\n\
             setlocal enableextensions disabledelayedexpansion\r\n\
             chcp 65001 >nul\r\n\
             pushd \"{dir}\" >nul || goto bad_directory\r\n\
             call \"%~dp0command.cmd\" >\"%~dp0output\"\r\n\
             >\"%~dp0status\" echo %errorlevel%\r\n\
             popd\r\n\
             goto done\r\n\
             :bad_directory\r\n\
             >\"%~dp0status\" echo bad-directory\r\n\
             :done\r\n\
             ren \"%~dp0status\" done\r\n"
        ),
    )?;
    Ok(script)
}

#[cfg(unix)]
fn write_scripts(command: &str, dir: &Path, files: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    // A terminal that is already running starts it somewhere else.
    let quoted = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
    let script = files.join("pick.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nfiles={}\necho $$ >\"$files/{PID}\"\nif cd {}; then\n(\n{command}\n) >\"$files/output\"\n\
             echo $? >\"$files/status\"\nelse\necho bad-directory >\"$files/status\"\nfi\nmv \"$files/status\" \"$files/done\"\n",
            quoted(files),
            quoted(dir)
        ),
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
    Ok(script)
}

#[cfg(windows)]
fn default_terminal(script: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut run = Command::new("cmd");
    // `start` gives the new console's own handles to the command, whatever futae's are. Pickers
    // check for a terminal, and `2>CON` wouldn't pass for one.
    run.raw_arg(format!(
        "/d /s /c \"start \"futae\" /wait cmd /d /c \"{}\"\"",
        script.display()
    ))
    .creation_flags(CREATE_NO_WINDOW);
    run
}

#[cfg(target_os = "macos")]
fn default_terminal(script: &Path) -> Command {
    let mut run = Command::new("open");
    run.args(["-a", "Terminal"]).arg(script);
    run
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_terminal(script: &Path) -> Command {
    let mut run = Command::new("x-terminal-emulator");
    run.arg("-e").arg(script);
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_path_in_what_pickers_print() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let file = dir.join("議事録 1.txt");
        fs::write(&file, "").unwrap();
        let absolute = file.to_str().unwrap();
        for line in [
            absolute.to_string(),
            "議事録 1.txt".into(),
            format!("{absolute}:12:3:let a: u8 = 1;"),
            "議事録 1.txt:7:text".into(),
        ] {
            assert_eq!(path_in(&line, dir).as_ref(), Some(&file), "{line}");
        }
        assert_eq!(path_in(dir.to_str().unwrap(), dir).as_deref(), Some(dir));
        #[cfg(windows)]
        fs::write(dir.join("C"), "").unwrap();
        for line in ["gone.txt", "gone.txt:1:2:x", "C:\\gone\\gone.txt"] {
            assert_eq!(path_in(line, dir), None, "{line}");
        }
    }

    #[test]
    fn picker_output_preserves_leading_whitespace() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let selected = dir.join(" report.txt");
        fs::write(dir.join("report.txt"), "").unwrap();
        assert_eq!(path_in(" report.txt", dir), None);
        fs::write(&selected, "").unwrap();
        fs::write(dir.join("~"), "").unwrap();
        assert_eq!(path_in("~", dir), Some(dir.join("~")));
        for output in [" report.txt", " report.txt:1:1:text"] {
            assert_eq!(path_in(output, dir).as_ref(), Some(&selected), "{output}");
        }
    }

    /// Runs the script for real, without a window.
    fn run(command: &str, dir: &Path, terminal_dir: &Path) -> Result<Option<PathBuf>, String> {
        let shell: &[&str] = if cfg!(windows) { &[] } else { &["sh"] };
        let files = tempfile::tempdir().unwrap();
        let script = write_scripts(command, dir, files.path()).unwrap();
        #[cfg(windows)]
        let mut run = {
            use std::os::windows::process::CommandExt;
            let mut run = Command::new("cmd");
            // A console without a window.
            run.args(["/d", "/v:on", "/c"]).creation_flags(0x0800_0000);
            run
        };
        #[cfg(unix)]
        let mut run = Command::new(shell[0]);
        let _ = shell;
        run.arg(script).current_dir(terminal_dir).status().unwrap();
        let pick = Pick {
            files,
            ends_with_process: true,
        };
        assert!(pick.is_done());
        pick.chosen(dir)
    }

    #[test]
    fn a_picker_can_choose_one_character_files_and_directories() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let file = dir.join("a");
        let folder = dir.join("b");
        fs::write(&file, "").unwrap();
        fs::create_dir(&folder).unwrap();

        assert_eq!(run("echo a", dir, dir), Ok(Some(file.clone())));
        assert_eq!(run("echo a:1:1:text", dir, dir), Ok(Some(file)));
        assert_eq!(run("echo b", dir, dir), Ok(Some(folder)));
    }

    #[test]
    fn a_command_runs_in_the_directory_and_reports_its_choice() {
        let root = tempfile::tempdir().unwrap();
        let terminal_dir = root.path();
        let dir = terminal_dir.join("a & 資料's %CD% !CD!");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("議事録.txt"), "").unwrap();
        fs::write(dir.join("report.txt"), "議事録.txt\n").unwrap();
        fs::write(terminal_dir.join("report.txt"), "report.txt\n").unwrap();
        #[cfg(windows)]
        let command = "type report.txt";
        #[cfg(unix)]
        let command = "cat report.txt";
        assert_eq!(
            run(command, &dir, terminal_dir),
            Ok(Some(dir.join("議事録.txt")))
        );
        assert_eq!(run("cd .", &dir, terminal_dir), Ok(None));
        assert!(run("echo gone.txt", &dir, terminal_dir).is_err());
        assert_eq!(
            run("no-such-command-here", &dir, terminal_dir),
            Err("command not found".into())
        );
    }

    #[test]
    fn a_script_that_stops_before_it_is_done_is_abandoned() {
        use std::{
            process::Stdio,
            thread::sleep,
            time::{Duration, Instant},
        };
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        // Waits for a line that never comes, in the script's own process.
        #[cfg(windows)]
        let command = "set /p line=";
        #[cfg(unix)]
        let command = "read line";
        let files = tempfile::tempdir().unwrap();
        let script = write_scripts(command, dir, files.path()).unwrap();
        let pick = Pick {
            files,
            ends_with_process: false,
        };
        #[cfg(windows)]
        let mut run = {
            use std::os::windows::process::CommandExt;
            let mut run = Command::new("cmd");
            run.args(["/d", "/c"]).creation_flags(0x0800_0000);
            run
        };
        #[cfg(unix)]
        let mut run = Command::new("sh");
        assert!(!pick.is_abandoned(), "not started yet");
        let mut script = run
            .arg(script)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        #[cfg(windows)]
        let marker = pick.files.path().join(ALIVE);
        #[cfg(unix)]
        let marker = pick.files.path().join(PID);
        while !marker.exists() {
            assert!(started.elapsed() < Duration::from_secs(10), "never started");
            sleep(Duration::from_millis(10));
        }
        sleep(Duration::from_millis(200));
        assert!(!pick.is_abandoned(), "still running");
        script.kill().unwrap();
        script.wait().unwrap();
        let stopped = Instant::now();
        while !pick.is_abandoned() {
            assert!(stopped.elapsed() < Duration::from_secs(10), "never noticed");
            sleep(Duration::from_millis(10));
        }
        assert!(!pick.is_done());
    }

    #[test]
    fn a_missing_pane_directory_prevents_the_picker_from_running() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("missing");
        assert_eq!(
            run("echo wrong", &dir, root.path()),
            Err(format!("cannot open picker directory: {}", dir.display()))
        );
    }
}
