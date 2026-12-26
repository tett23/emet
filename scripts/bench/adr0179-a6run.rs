//! Measure one evaluation after warming the standard library (Emet ADR 0179).
#![allow(unsafe_code)]

use emet::eval::{EvalConfig, compile_and_eval};

unsafe extern "C" {
    fn proc_pid_rusage(pid: i32, flavor: i32, buf: *mut u64) -> i32;
    fn getpid() -> i32;
}

fn instructions() -> u64 {
    let mut usage = [0_u64; 64];
    // rusage_info_v4 has a two-word UUID followed by ri_instructions at index 29.
    assert_eq!(
        unsafe { proc_pid_rusage(getpid(), 4, usage.as_mut_ptr()) },
        0
    );
    usage[31]
}

fn main() {
    let path = std::env::args().nth(1).expect("Emet source path");
    let source = std::fs::read_to_string(path).expect("read Emet source");
    let config = EvalConfig {
        step_limit: u64::MAX,
        ..EvalConfig::default()
    };
    let run = |source: &str| {
        compile_and_eval("a.emet", source, "main", vec![], &config)
            .map(|result| format!("{:?}", result.value))
            .unwrap_or_else(|bag| panic!("{:?}", bag.resolve()))
    };
    run("import std::List\nimport std::Map\n\npub main :: Int\nmain = 1\n");
    let before = instructions();
    let start = std::time::Instant::now();
    let value = run(&source);
    let seconds = start.elapsed().as_secs_f64();
    let after = instructions();
    println!("{seconds} {} {value}", after - before);
}
