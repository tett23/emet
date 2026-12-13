#[cfg(unix)]
#[test]
fn adr0056_i2_i4_child_pipes() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    use emet::cbor::encode_cbor;
    use emet::json::parse_json;
    use emet::peg_json::{PegHsConfig, decode_peg_cbor, run_peg_hs_parse_cbor};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("emet-cbor-{}-{nonce}", std::process::id()));
    fs::create_dir(&directory).expect("create fixture directory");
    let script = directory.join("peg-hs");
    let fixture = directory.join("result.cbor");
    let marker = directory.join("marker");

    let response = r#"{
      "cst":{"type":"error","kind":"ERROR","label":"long-label","range":{
        "start":{"offset":0,"line":1,"column":1},"end":{"offset":0,"line":1,"column":1}
      },"children":[]},
      "ast":null,"errors":[{
        "range":{"start":{"offset":0,"line":1,"column":1},"end":{"offset":0,"line":1,"column":1}},
        "label":null,"message":"parse error","expected":[],"rendered":"1:1: parse error"
      }]
    }"#;
    let response = response.replace("long-label", &"𐀀".repeat(32_768));
    let json = parse_json(&response).expect("fixture JSON");
    let encoded = encode_cbor(&json).expect("fixture CBOR");
    fs::write(&fixture, &encoded).expect("write fixture");
    let baseline = decode_peg_cbor(&encoded).expect("decode fixture");

    // A regression must fail the test rather than leave a child stuck on a full pipe.
    let wait_for_write = r#"
wait_for_write() {
    writer=$1
    (sleep 10; kill "$writer" 2>/dev/null || :) </dev/null >/dev/null 2>&1 &
    watchdog=$!
    wait "$writer"
    result=$?
    kill "$watchdog" 2>/dev/null || :
    wait "$watchdog" 2>/dev/null || :
    return "$result"
}
"#;

    fs::write(
        &script,
        [
            "#!/bin/sh\n",
            wait_for_write,
            "dd if=/dev/zero bs=65536 count=8 >&2 2>/dev/null &\n",
            "wait_for_write $! || exit 2\n",
            "cat \"$5\"\n",
            "exit 1\n",
        ]
        .concat(),
    )
    .expect("write recovery script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).expect("chmod");
    let config = PegHsConfig {
        peg_hs_path: Some(script.clone()),
        interpret: true,
        ..PegHsConfig::default()
    };
    let output = run_peg_hs_parse_cbor(&fixture, &marker, &config)
        .expect("both pipes are read and recovery result is returned");
    assert_eq!(output, baseline);
    assert_eq!(output.errors.len(), 1);

    fs::write(
        &script,
        [
            "#!/bin/sh\n",
            wait_for_write,
            "printf '\\377'\n",
            "dd if=/dev/zero bs=65536 count=8 2>/dev/null &\n",
            "wait_for_write $! || exit 2\n",
            ": > \"$6\"\n",
            "echo 'fixture-stderr' >&2\n",
        ]
        .concat(),
    )
    .expect("write malformed-output script");
    let bag = run_peg_hs_parse_cbor(&fixture, &marker, &config).expect_err("malformed payload");
    assert!(
        marker.is_file(),
        "remaining stdout was drained and child finished"
    );
    let messages = bag.resolve();
    assert_eq!(messages[0].code().as_str(), "E01014");
    assert!(
        messages
            .iter()
            .any(|diag| diag.message().contains("fixture-stderr"))
    );

    fs::remove_dir_all(&directory).expect("remove fixture directory");
}
