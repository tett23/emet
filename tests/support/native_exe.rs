use std::io::ErrorKind;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Runs a program that this process has just written. On Linux the program is busy while a
/// child that another test forked still has the file open, until that child calls `exec`.
pub fn output(cmd: &mut Command) -> std::io::Result<Output> {
    let start = Instant::now();
    loop {
        match cmd.output() {
            Err(e)
                if e.kind() == ErrorKind::ExecutableFileBusy
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            res => return res,
        }
    }
}
