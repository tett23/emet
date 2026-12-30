//! Records what a host passes through the C ABI, so that `emet-replay` can run it again.
//!
//! `EMET_RECORD` names the directory of the records. Nothing is recorded without it.

use std::fs::File;
use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

static LOG: OnceLock<Option<Mutex<File>>> = OnceLock::new();

fn log() -> Option<&'static Mutex<File>> {
    LOG.get_or_init(|| {
        let dir = std::env::var_os("EMET_RECORD")?;
        let name = format!("{}.rec", std::process::id());
        File::create(std::path::Path::new(&dir).join(name))
            .ok()
            .map(Mutex::new)
    })
    .as_ref()
}

fn thread_number() -> u64 {
    thread_local!(static NUMBER: u64 = {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    });
    NUMBER.with(|number| *number)
}

/// Appends an event: its tag, the thread, the object it is about, a status, and its bytes.
pub(crate) fn event(tag: u8, object: usize, status: i32, parts: &[&[u8]]) {
    let Some(log) = log() else {
        return;
    };
    let mut out = vec![tag];
    out.extend(thread_number().to_le_bytes());
    out.extend((object as u64).to_le_bytes());
    out.extend(i64::from(status).to_le_bytes());
    out.extend((parts.len() as u64).to_le_bytes());
    for part in parts {
        out.extend((part.len() as u64).to_le_bytes());
        out.extend(*part);
    }
    let mut file = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = file.write_all(&out);
}
