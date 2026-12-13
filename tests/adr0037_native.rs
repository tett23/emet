#[test]
fn adr0037_i3_native_os_and_musl_runtime_tests_preserved() {
    use emet::runtime::os::{self, SigNote};
    use emet::runtime::x509::CertPool;

    let pid = os::pid().expect("host os::pid");
    assert!(pid > 0, "pid must be positive");

    let t0 = os::monotonic_nanos().expect("monotonic_nanos t0");
    os::sleep_ms(1).expect("sleep_ms(1)");
    let t1 = os::monotonic_nanos().expect("monotonic_nanos t1");
    assert!(t1 >= t0, "monotonic clock must be non-decreasing");

    let wall = os::wall_time_secs().expect("wall_time_secs");
    assert!(wall > 1_700_000_000, "unexpected wall_time_secs: {wall}");

    let mut entropy = [0u8; 32];
    os::random_bytes(&mut entropy).expect("random_bytes");
    assert!(
        entropy.iter().any(|&b| b != 0),
        "random_bytes must not return all-zero entropy"
    );

    let note = SigNote::new().expect("SigNote::new");
    assert!(!note.read_is_nonblocking());
    assert!(note.write_is_nonblocking());
    note.wake().expect("SigNote::wake");
    assert!(note.try_wait().expect("SigNote::try_wait after wake"));
    assert!(!note.try_wait().expect("SigNote::try_wait drained"));
    note.wake().expect("SigNote::wake before wait");
    note.wait().expect("SigNote::wait");

    let roots = CertPool::load_system_roots();
    if cfg!(target_os = "macos") {
        assert!(roots.is_system_trust());
    } else if cfg!(target_os = "linux") {
        assert!(!roots.is_system_trust());
    }
}
