//! Retry a newly written native executable while Linux still holds it open.

use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    let start = Instant::now();
    loop {
        match cmd.spawn() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}
